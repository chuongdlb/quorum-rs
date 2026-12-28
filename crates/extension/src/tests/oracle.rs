//! Differential tests against the Go implementation (`tests/oracle`, linking the GoQuorum source
//! tree). PORTING rule 11: a missing Go toolchain fails the tests; only `QUORUM_NO_GO_ORACLE=1`
//! skips them (printed).
//!
//! * `vectors`: the calldata of every management contract call, the transactions the bindings
//!   build (public and private), the packed event data and the topics: byte for byte.
//! * `stateset`: the private state root (and managed parties, privacy metadata, account) after
//!   applying StateShared logs with the Go `ExtensionHandler` and with the Rust one, for a table
//!   of scenarios, both fed with the same fake PTM.
//! * `datafile`: `activeExtensions.json` written by Go and read by Rust, and the reverse.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock};

use quorum_accounts::abi::bind::{CallOpts, PrivateTxArgs, TransactOpts};
use quorum_accounts::abi::ArgumentsExt;
use quorum_common::{Address, EncryptedPayloadHash, Hash, U256};
use quorum_core::mps::{PrivateStateMetadata, PrivateStateType};
use quorum_private::engine::{ExtraMetadata, PtmError};
use quorum_types::{Log, PrivacyFlagType, PrivateStateIdentifier, Transaction};
use serde_json::{json, Value};

use super::data_file::{sample_psi_contracts, sample_contract};
use super::mocks::{MockPsmr, MockPtm, Recorder};
use crate::contract::*;
use crate::data_handler::{marshal, DataHandler, JsonFileDataHandler, PsiContracts, EXTENSION_CONTRACT_DATA};
use crate::privacy_extension::ExtensionHandler;
use crate::types::ExtensionContract;

const GO_BIN_DIR: &str = "/Users/henry/source/quorum-rs-toolchain/go1.20/go/bin";
const GOPATH: &str = "/Users/henry/source/quorum-rs-toolchain/gopath";
fn gocache_dir() -> std::path::PathBuf {
    // The toolchain is read-only: never point Go's build cache into it.
    let d = std::env::var_os("QUORUM_GOCACHE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("quorum-rs-gocache"));
    let _ = std::fs::create_dir_all(&d);
    d
}

fn oracle_disabled(test: &str) -> bool {
    if std::env::var("QUORUM_NO_GO_ORACLE").as_deref() == Ok("1") {
        eprintln!("SKIPPED {test}: QUORUM_NO_GO_ORACLE=1");
        return true;
    }
    false
}

fn oracle_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/oracle");
        // one binary per machine, replaced atomically by every process that builds it (no per-process leftovers)
        let out = std::env::temp_dir().join("extension-go-oracle-bin");
        let tmp_out = std::env::temp_dir().join(format!("extension-go-oracle-{}.tmp", std::process::id()));
        let path = format!("{}:{}", GO_BIN_DIR, std::env::var("PATH").unwrap_or_default());
        let st = Command::new("go")
            .args(["build", "-o"])
            .arg(&tmp_out)
            .arg(".")
            .current_dir(&src)
            .env("PATH", path)
            .env("GOPATH", GOPATH)
            .env("GOCACHE", gocache_dir())
            .env("GOFLAGS", "-mod=mod")
            .output()
            .expect("go toolchain not found");
        assert!(st.status.success(), "building the Go oracle failed:\n{}", String::from_utf8_lossy(&st.stderr));
        std::fs::rename(&tmp_out, &out).expect("installing the Go oracle binary");
        out
    })
}

fn oracle(args: &[&str], input: &str) -> String {
    let mut child = Command::new(oracle_bin()).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect("running the oracle");
    let mut stdin = child.stdin.take().unwrap();
    let data = input.to_string();
    let w = std::thread::spawn(move || {
        let _ = stdin.write_all(data.as_bytes());
    });
    let out = child.wait_with_output().unwrap();
    w.join().unwrap();
    assert!(out.status.success(), "oracle {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

fn hx(b: &[u8]) -> String {
    format!("0x{}", hex::encode(b))
}

// ------------------------------------------------------------------------------------------
// vectors

fn tx_vector(tx: &Transaction, args: &PrivateTxArgs) -> Value {
    json!({
        "data": hx(tx.data()),
        "to": tx.to().map(|a| a.hex()).unwrap_or_default(),
        "nonce": tx.nonce(),
        "gas": tx.gas(),
        "gasPrice": tx.gas_price().to_string(),
        "value": tx.value().to_string(),
        "isPrivate": tx.is_private(),
        "privateFor": args.private_for,
    })
}

fn opts(private: bool) -> TransactOpts {
    let signer: quorum_accounts::abi::bind::SignerFn = Arc::new(|_a, tx| Ok(tx.clone()));
    let mut o = TransactOpts { from: Address::from_hex("0x1111111111111111111111111111111111111111"), signer: Some(signer), gas_limit: 4712384, gas_price: Some(U256::ZERO), ..Default::default() };
    if private {
        o.private_from = "BULeR8JyUWhiuuCMU/HLA0Q5pzkYT+cHII3ZKBey3Bo=".to_string();
        o.private_for = Some(vec!["QfeDAys9MPDs2XHExtc84jKGHxZg/aj52DTh0vtA3Xc=".to_string(), "1iTZde/ndBHvzhcl7V68x44Vx7pl8nwx9LqnM/AfJUg=".to_string()]);
    }
    o
}

#[test]
fn contract_calls_transactions_and_events_match_go() {
    if oracle_disabled("contract_calls_transactions_and_events_match_go") {
        return;
    }
    let go: Value = serde_json::from_str(&oracle(&["vectors"], "")).unwrap();

    // the ABI and the bytecode are the Go constants, character for character
    assert_eq!(go["abi"].as_str().unwrap(), CONTRACT_EXTENDER_ABI.trim_end());
    assert_eq!(go["bin"].as_str().unwrap(), CONTRACT_EXTENDER_BIN.trim_end());

    // topics
    let topics = go["topics"].as_object().unwrap();
    let ours = [
        ("AllNodesHaveAccepted", ALL_NODES_HAVE_ACCEPTED_TOPIC_HASH),
        ("CanPerformStateShare", CAN_PERFORM_STATE_SHARE_TOPIC_HASH),
        ("ExtensionFinished", EXTENSION_FINISHED_TOPIC_HASH),
        ("NewContractExtensionContractCreated", NEW_CONTRACT_EXTENSION_CONTRACT_CREATED_TOPIC_HASH),
        ("NewVote", NEW_VOTE_TOPIC_HASH),
        ("StateShared", STATE_SHARED_TOPIC_HASH),
        ("UpdateMembers", UPDATE_MEMBERS_TOPIC_HASH),
    ];
    assert_eq!(topics.len(), ours.len());
    for (name, t) in ours {
        assert_eq!(topics[name].as_str().unwrap(), t, "{name}");
        // and the hash is what the ABI says
        let ev = parsed_abi().events.get(name).unwrap_or_else(|| panic!("event {name}"));
        assert_eq!(ev.id.0.to_vec(), hex::decode(&t[2..]).unwrap(), "{name} id");
    }

    // calls: the calldata Rust builds and the decoding of the answers Go got
    let rec = Arc::new(Recorder::default());
    let calls = go["calls"].as_object().unwrap();
    for (name, c) in calls {
        let answer = hex::decode(&c["answer"].as_str().unwrap()[2..]).unwrap();
        let sel = hex::decode(&c["calldata"].as_str().unwrap()[2..4 + 8 - 2]).unwrap();
        rec.answers.lock().unwrap().insert(sel, answer);
        let _ = name;
    }
    let mgmt = Address::from_hex("0x9ccd1e1089c79fe1cca81601fc9ccfa24f77eb58");
    let c = ContractExtender::new(mgmt, rec.clone());
    let pending = CallOpts { pending: true, from: Address::from_hex("0x1111111111111111111111111111111111111111"), ..Default::default() };
    let none = CallOpts::default();
    let mut got: BTreeMap<&str, (String, String)> = BTreeMap::new();
    let mut take = |name: &'static str, v: String, rec: &Recorder| {
        let cd = rec.calls.lock().unwrap().last().cloned().unwrap();
        got.insert(name, (hx(&cd), v));
    };
    let v = c.check_if_extension_finished(&pending).unwrap();
    take("checkIfExtensionFinished", v.to_string(), &rec);
    let v = c.check_if_voted(&pending).unwrap();
    take("checkIfVoted", v.to_string(), &rec);
    let v = c.contract_to_extend(&pending).unwrap();
    take("contractToExtend", v.hex(), &rec);
    let v = c.creator(&none).unwrap();
    take("creator", v.hex(), &rec);
    let v = c.total_number_of_voters(&none).unwrap();
    take("totalNumberOfVoters", v.to_string(), &rec);
    let v = c.wallet_addresses_to_vote(&none, 2).unwrap();
    take("walletAddressesToVote", v.hex(), &rec);
    let v = c.shared_data_hash(&none).unwrap();
    take("sharedDataHash", v, &rec);
    assert_eq!(got.len(), calls.len());
    for (name, (cd, val)) in &got {
        assert_eq!(cd, calls[*name]["calldata"].as_str().unwrap(), "{name} calldata");
        assert_eq!(val, calls[*name]["value"].as_str().unwrap(), "{name} value");
    }
    // the calldata helpers used by the tests and the service are the same bytes
    assert_eq!(hx(&ContractExtender::calldata_wallet_addresses_to_vote(2)), calls["walletAddressesToVote"]["calldata"].as_str().unwrap());

    // transactions
    let txs = go["txs"].as_object().unwrap();
    let mut n = 0;
    for private in [true, false] {
        let tag = if private { "private" } else { "public" };
        let mut check = |name: String, rec: &Recorder| {
            let sent = rec.sent.lock().unwrap().pop().unwrap();
            assert_eq!(tx_vector(&sent.0, &sent.1), txs[&name], "{name}");
            n += 1;
        };
        for vote in [true, false] {
            c.do_vote(&mut opts(private), vote, "0xabcdef0123").unwrap();
            check(format!("doVote_{vote}_{tag}"), &rec);
        }
        c.finish(&mut opts(private)).unwrap();
        check(format!("finish_{tag}"), &rec);
        c.set_shared_state_hash(&mut opts(private), "abcdEFGH+/==").unwrap();
        check(format!("setSharedStateHash_{tag}"), &rec);
        ContractExtender::deploy(
            &mut opts(private),
            rec.clone(),
            Address::from_hex("0x2222222222222222222222222222222222222222"),
            Address::from_hex("0xdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef"),
            "1234567891234567891234567891234567891234567=",
        )
        .unwrap();
        check(format!("deploy_{tag}"), &rec);
    }
    assert_eq!(n, txs.len());

    // the deployment data (bytecode and constructor arguments) of a public deployment
    let dd = ContractExtender::deployment_data(
        Address::from_hex("0x2222222222222222222222222222222222222222"),
        Address::from_hex("0xdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef"),
        "1234567891234567891234567891234567891234567=",
    )
    .unwrap();
    assert_eq!(hx(&dd), txs["deploy_public"]["data"].as_str().unwrap());

    // events: pack in Rust what Go packed, and unpack Go's data
    let ev = &go["events"];
    let data = hex::decode(&ev["stateShared"]["data"].as_str().unwrap()[2..]).unwrap();
    let (a, h, u) = unpack_state_shared_log(&data).unwrap();
    assert_eq!(a.hex(), ev["stateShared"]["address"].as_str().unwrap());
    assert_eq!(h, ev["stateShared"]["hash"].as_str().unwrap());
    assert_eq!(u, ev["stateShared"]["uuid"].as_str().unwrap());
    assert_eq!(ev["stateSharedTruncatedFails"], json!(true));
    assert!(unpack_state_shared_log(&data[..40]).is_err());
    let data = hex::decode(&ev["created"]["data"].as_str().unwrap()[2..]).unwrap();
    let e = unpack_new_extension_created_log(&data).unwrap();
    assert_eq!(e.to_extend.hex(), ev["created"]["toExtend"].as_str().unwrap());
    assert_eq!(e.recipient_ptm_key, ev["created"]["key"].as_str().unwrap());
    assert_eq!(e.recipient_address.hex(), ev["created"]["recipient"].as_str().unwrap());
}

// ------------------------------------------------------------------------------------------
// state setting

struct Event {
    extended: &'static str,
    log_address: &'static str,
    state_json: String,
    state_hash: String,
    uuid: String,
    flag: u64,
    managed: Vec<&'static str>,
    is_sender: bool,
    sender_psi: &'static str,
    missing: bool,
    decrypt_as: &'static str,
    extra_logs: usize,
    /// more StateShared logs of the same contract in the same call: (uuid, state hash, is sender, before the main log)
    others: Vec<(String, String, bool, bool)>,
}

struct Scenario {
    name: &'static str,
    psi: &'static str,
    multitenant: bool,
    events: Vec<Event>,
}

const A: &str = "0x2222222222222222222222222222222222222222";
const B: &str = "0x3333333333333333333333333333333333333333";
const MGMT: &str = "0x9ccd1e1089c79fe1cca81601fc9ccfa24f77eb58";

fn b64_hash(i: u8) -> String {
    quorum_common::base64::encode_std(&[i; 64])
}

fn uuid(i: u8) -> String {
    hx(&[i.wrapping_add(100); 64])
}

fn dump(addr: &str, balance: &str, nonce: &str, code: &str, storage: &str) -> String {
    format!(r#"{{"{addr}":{{"state":{{"balance":"{balance}","nonce":{nonce},"root":"56e81f171bcc55a6ff8345e692c0f86e5b48e01b996cadc001622fb5e363b421","codeHash":"87874902497a5bb968da31a2998d8f22e949d1ef6214bcdedd8bae24cca4b9e3","code":"{code}","storage":{{{storage}}}}}}}}}"#)
}

const K1: &str = "0x56e81f171bcc55a6ff8345e692c0f86e5b48e01b996cadc001622fb5e363b421";
const K2: &str = "0x0000000000000000000000000000000000000000000000000000000000000001";
const K3: &str = "0xAB00000000000000000000000000000000000000000000000000000000000002";

fn ev(i: u8, state_json: String) -> Event {
    Event {
        extended: A,
        log_address: MGMT,
        state_json,
        state_hash: b64_hash(i),
        uuid: uuid(i),
        flag: 0,
        managed: vec![],
        is_sender: true,
        sender_psi: "private",
        missing: false,
        decrypt_as: "",
        extra_logs: 0,
        others: vec![],
    }
}

fn simple() -> String {
    dump(A, "22", "5", "03030303030303", &format!(r#""{K1}":"2a""#))
}

fn scenarios() -> Vec<Scenario> {
    let sc = |name, psi, multitenant, events| Scenario { name, psi, multitenant, events };
    let mut v = Vec::new();
    v.push(sc("standard private", "private", false, vec![ev(1, simple())]));
    v.push(sc("party protection", "private", false, vec![Event { flag: 1, ..ev(2, simple()) }]));
    v.push(sc("mandatory recipients", "private", false, vec![Event { flag: 2, ..ev(3, simple()) }]));
    v.push(sc(
        "state validation, big values, several keys",
        "private",
        false,
        vec![Event {
            flag: 3,
            ..ev(
                4,
                dump(
                    A,
                    "1606938044258990275541962092341162602522202993782792835301376",
                    "18446744073709551615",
                    &"60806040".repeat(200),
                    &format!(r#""{K1}":"2a","{K2}":"0x00ff","{K3}":"abc""#),
                ),
            )
        }],
    ));
    v.push(sc("multitenant managed parties", "psi1", true, vec![Event { flag: 1, managed: vec!["a", "b"], sender_psi: "psi1", ..ev(5, simple()) }]));
    v.push(sc("managed parties ignored without multitenancy", "private", false, vec![Event { flag: 1, managed: vec!["a"], ..ev(6, simple()) }]));
    v.push(sc("not the sender", "private", false, vec![Event { is_sender: false, ..ev(7, simple()) }]));
    v.push(sc("sender in another psi", "private", false, vec![Event { sender_psi: "other", ..ev(8, simple()) }]));
    v.push(sc("account mismatch", "private", false, vec![ev(9, dump(B, "22", "5", "03", ""))]));
    v.push(sc("two accounts", "private", false, vec![ev(10, format!("{}", simple()).replacen("}}}}", "}},\"0x3333333333333333333333333333333333333333\":{\"state\":{\"balance\":\"1\"}}}", 1))]));
    v.push(sc("invalid balance reverts", "private", false, vec![ev(11, dump(A, "12x", "5", "03", ""))]));
    // a negative balance ("-5") makes Go panic when the state is committed (rlp cannot encode a
    // negative big.Int), see `state_set::negative_or_oversized_balance_is_rejected`
    v.push(sc("state missing in the ptm", "private", false, vec![Event { missing: true, ..ev(13, simple()) }]));
    v.push(sc("empty uuid", "private", false, vec![Event { uuid: String::new(), ..ev(14, simple()) }]));
    v.push(sc("uuid carries another address", "private", false, vec![Event { decrypt_as: B, ..ev(15, simple()) }]));
    v.push(sc("foreign logs are ignored", "private", false, vec![Event { extra_logs: 2, ..ev(16, simple()) }]));
    v.push(sc("storage key without 0x prefix", "private", false, vec![ev(17, dump(A, "22", "5", "03", r#""56e81f171bcc55a6ff8345e692c0f86e5b48e01b996cadc001622fb5e363b421":"2a""#))]));
    v.push(sc("storage key too short", "private", false, vec![ev(18, dump(A, "22", "5", "03", r#""0x56":"2a""#))]));
    v.push(sc("nonce as a string", "private", false, vec![ev(19, simple().replace(r#""nonce":5"#, r#""nonce":"5""#))]));
    v.push(sc("nonce as a float", "private", false, vec![ev(20, simple().replace(r#""nonce":5"#, r#""nonce":5.0"#))]));
    v.push(sc("code with a bad digit keeps the prefix", "private", false, vec![ev(21, dump(A, "22", "5", "0303zz03", ""))]));
    v.push(sc("code with a 0x prefix is empty", "private", false, vec![ev(22, dump(A, "22", "5", "0x0303", ""))]));
    v.push(sc("empty code: contract not created again", "private", false, vec![ev(23, dump(A, "7", "0", "", &format!(r#""{K2}":"01""#)))]));
    v.push(sc("member names are case insensitive", "private", false, vec![ev(24, simple().replace("balance", "BALANCE").replace("\"state\"", "\"State\""))]));
    v.push(sc("document is not an object", "private", false, vec![ev(25, "[1]".to_string())]));
    v.push(sc("document is null", "private", false, vec![ev(26, "null".to_string())]));
    v.push(sc("document is not json", "private", false, vec![ev(27, "{".to_string())]));
    v.push(sc("address member of an account", "private", false, vec![ev(28, simple().replace(r#""nonce":5"#, r#""nonce":5,"address":"0x1111111111111111111111111111111111111111""#))]));
    v.push(sc("bad address member of an account", "private", false, vec![ev(29, simple().replace(r#""nonce":5"#, r#""nonce":5,"address":"11""#))]));
    // the contract exists already: only the privacy metadata (and the managed parties) change
    v.push(sc(
        "existing contract: metadata updated",
        "psi1",
        true,
        vec![
            Event { flag: 1, managed: vec!["a"], sender_psi: "psi1", ..ev(30, simple()) },
            Event { flag: 1, managed: vec!["a", "b"], sender_psi: "psi1", ..ev(31, simple()) },
        ],
    ));
    v.push(sc(
        "existing contract: standard private is not touched",
        "private",
        false,
        vec![ev(32, simple()), ev(33, simple())],
    ));
    v.push(sc(
        "existing contract: no multitenancy",
        "private",
        false,
        vec![Event { flag: 3, ..ev(34, simple()) }, Event { flag: 3, managed: vec!["x"], ..ev(35, simple()) }],
    ));
    // the real shape of a share: setSharedStateHash emits one StateShared log per stored uuid,
    // so one call carries several logs of the same contract
    let foreign = |i: u8, own: bool, before: bool| (uuid(i), b64_hash(i.wrapping_add(50)), own, before);
    v.push(sc(
        "several logs, fresh recipient: foreign, own, foreign",
        "private",
        false,
        vec![Event { flag: 1, others: vec![foreign(60, false, true), foreign(61, false, false)], ..ev(36, simple()) }],
    ));
    v.push(sc(
        "several logs, fresh recipient: two own logs (the second sees the state just written)",
        "private",
        true,
        vec![Event { flag: 1, managed: vec!["a"], others: vec![foreign(62, true, false)], ..ev(37, simple()) }],
    ));
    v.push(sc(
        "several logs, fresh recipient: own log is the last of three",
        "private",
        false,
        vec![Event { flag: 3, others: vec![foreign(63, false, true), foreign(64, false, true)], ..ev(38, simple()) }],
    ));
    v.push(sc(
        "several logs, existing party: the metadata is updated once",
        "psi1",
        true,
        vec![
            Event { flag: 1, managed: vec!["a"], sender_psi: "psi1", ..ev(39, simple()) },
            Event { flag: 1, managed: vec!["a", "b"], sender_psi: "psi1", others: vec![foreign(65, true, false), foreign(66, true, false)], ..ev(40, simple()) },
        ],
    ));
    v.push(sc(
        "several logs, existing party, standard private",
        "private",
        false,
        vec![ev(41, simple()), Event { others: vec![foreign(67, true, true), foreign(68, true, false)], ..ev(42, simple()) }],
    ));
    // balances at the edge of 256 bits (Go keeps big integers)
    v.push(sc("balance 2^256-1", "private", false, vec![ev(43, dump(A, "115792089237316195423570985008687907853269984665640564039457584007913129639935", "1", "03", ""))]));
    v
}

fn scenario_json(scs: &[Scenario]) -> Value {
    Value::Array(
        scs.iter()
            .map(|s| {
                json!({
                    "name": s.name, "psi": s.psi, "multitenant": s.multitenant,
                    "events": s.events.iter().map(|e| json!({
                        "extended": e.extended, "logAddress": e.log_address, "stateJson": e.state_json,
                        "stateHash": e.state_hash, "uuid": e.uuid, "flag": e.flag, "managed": e.managed,
                        "isSender": e.is_sender, "senderPsi": e.sender_psi, "missing": e.missing,
                        "decryptAs": e.decrypt_as, "extraLogs": e.extra_logs,
                        "others": e.others.iter().map(|(u, h, s, b)| json!({"uuid": u, "stateHash": h, "isSender": s, "before": b})).collect::<Vec<_>>(),
                    })).collect::<Vec<_>>(),
                })
            })
            .collect(),
    )
}

fn parse_b64(s: &str) -> EncryptedPayloadHash {
    quorum_common::base64_to_encrypted_payload_hash(s).unwrap()
}

#[test]
fn state_set_matches_go() {
    if oracle_disabled("state_set_matches_go") {
        return;
    }
    let scs = scenarios();
    let go: Vec<Value> = serde_json::from_str(&oracle(&["stateset"], &scenario_json(&scs).to_string())).unwrap();
    assert_eq!(go.len(), scs.len());
    let mut changed = 0;

    for (sc, g) in scs.iter().zip(&go) {
        assert_eq!(g["name"], sc.name);
        let statedb = super::state_set::new_statedb();
        let go_results = g["results"].as_array().unwrap();
        assert_eq!(go_results.len(), sc.events.len(), "{}", sc.name);
        for (i, (e, gr)) in sc.events.iter().zip(go_results).enumerate() {
            let what = format!("{} (event {i})", sc.name);
            let ptm = MockPtm::new();
            if !e.uuid.is_empty() {
                let uh = quorum_common::bytes_to_encrypted_payload_hash(&quorum_common::bytes::from_hex(&e.uuid));
                ptm.receive_by_hash.lock().unwrap().insert(uh, Ok(("sender".into(), vec![], Some(br#"{"somedata":"val"}"#.to_vec()), None)));
            }
            let sh = parse_b64(&e.state_hash);
            let state_answer = if e.missing {
                Err(PtmError::new("not found"))
            } else {
                Ok(("sender".to_string(), e.managed.iter().map(|s| s.to_string()).collect(), Some(e.state_json.clone().into_bytes()), Some(ExtraMetadata { privacy_flag: PrivacyFlagType(e.flag), ..Default::default() })))
            };
            ptm.receive_by_hash.lock().unwrap().insert(sh, state_answer.clone());
            if !e.uuid.is_empty() {
                let uh = quorum_common::bytes_to_encrypted_payload_hash(&quorum_common::bytes::from_hex(&e.uuid));
                ptm.is_sender_by_hash.lock().unwrap().insert(uh, e.is_sender);
            }
            for (ou, oh, own, _) in &e.others {
                let uh = quorum_common::bytes_to_encrypted_payload_hash(&quorum_common::bytes::from_hex(ou));
                ptm.receive_by_hash.lock().unwrap().insert(uh, Ok(("sender".into(), vec![], Some(br#"{"somedata":"val"}"#.to_vec()), None)));
                ptm.receive_by_hash.lock().unwrap().insert(parse_b64(oh), state_answer.clone());
                ptm.is_sender_by_hash.lock().unwrap().insert(uh, *own);
            }
            *ptm.receive.lock().unwrap() = Some(Err(PtmError::new("not found")));
            *ptm.is_sender.lock().unwrap() = Some(Ok(e.is_sender));
            let decrypt_as = Address::from_hex(if e.decrypt_as.is_empty() { e.log_address } else { e.decrypt_as });
            *ptm.decrypt.lock().unwrap() = Some(Ok((decrypt_as.0.to_vec(), ExtraMetadata::default())));
            let handler = ExtensionHandler::new(ptm);
            handler.support_multitenancy(sc.multitenant);
            handler.set_psmr(Arc::new(MockPsmr::resolving(Arc::new(PrivateStateMetadata::new(PrivateStateIdentifier(e.sender_psi.to_string()), "", "", PrivateStateType::Resident, vec![])))));

            // the log data Go built (and so decoded by the Rust unpack in the handler)
            let data = hex::decode(&gr["logData"].as_str().unwrap()[2..]).unwrap();
            // the same bytes from the Rust packer
            let packed = parsed_abi()
                .events
                .get("StateShared")
                .unwrap()
                .inputs
                .non_indexed()
                .pack(&[quorum_accounts::abi::Value::Address(Address::from_hex(e.extended)), quorum_accounts::abi::Value::String(e.state_hash.clone()), quorum_accounts::abi::Value::String(e.uuid.clone())])
                .unwrap();
            assert_eq!(packed, data, "{what}: log data");

            let topic = Hash::from_hex(STATE_SHARED_TOPIC_HASH);
            let mut logs = Vec::new();
            for _ in 0..e.extra_logs {
                logs.push(Log { topics: vec![Hash::from_hex(NEW_VOTE_TOPIC_HASH)], data: data.clone(), ..Default::default() });
                logs.push(Log { topics: vec![topic, Hash::ZERO], data: data.clone(), ..Default::default() });
            }
            let mk = |hash: &str, uid: &str| {
                let d = parsed_abi()
                    .events
                    .get("StateShared")
                    .unwrap()
                    .inputs
                    .non_indexed()
                    .pack(&[quorum_accounts::abi::Value::Address(Address::from_hex(e.extended)), quorum_accounts::abi::Value::String(hash.to_string()), quorum_accounts::abi::Value::String(uid.to_string())])
                    .unwrap();
                Log { address: Address::from_hex(e.log_address), topics: vec![topic], data: d, ..Default::default() }
            };
            for (ou, oh, _, before) in &e.others {
                if *before {
                    logs.push(mk(oh, ou));
                }
            }
            logs.push(Log { address: Address::from_hex(e.log_address), topics: vec![topic], data, ..Default::default() });
            for (ou, oh, _, before) in &e.others {
                if !*before {
                    logs.push(mk(oh, ou));
                }
            }
            handler.check_extension_and_set_private_state(&logs, &statedb, &PrivateStateIdentifier(sc.psi.to_string()));

            let root = statedb.commit(true).unwrap();
            let a = Address::from_hex(e.extended);
            assert_eq!(root.hex(), gr["root"].as_str().unwrap(), "{what}: root");
            let managed = statedb.get_managed_parties(&a).unwrap();
            let go_managed: Vec<String> = gr["managed"].as_array().map(|v| v.iter().map(|s| s.as_str().unwrap().to_string()).collect()).unwrap_or_default();
            assert_eq!(managed, go_managed, "{what}: managed parties");
            match statedb.get_privacy_metadata(&a) {
                Ok(Some(pm)) => {
                    assert!(gr["hasPm"].as_bool().unwrap(), "{what}: Rust has privacy metadata, Go not");
                    assert_eq!(pm.creation_tx_hash.to_base64(), gr["pmHash"].as_str().unwrap(), "{what}: pm hash");
                    assert_eq!(pm.privacy_flag.0, gr["pmFlag"].as_u64().unwrap(), "{what}: pm flag");
                }
                _ => assert!(!gr["hasPm"].as_bool().unwrap(), "{what}: Go has privacy metadata, Rust not"),
            }
            let code = statedb.get_code(&a);
            assert_eq!(hx(&code), gr["code"].as_str().unwrap_or("0x"), "{what}: code");
            assert_eq!(!code.is_empty(), gr["hasCode"].as_bool().unwrap(), "{what}: has code");
            assert_eq!(statedb.get_balance(&a).to_string(), gr["balance"].as_str().unwrap(), "{what}: balance");
            assert_eq!(statedb.get_nonce(&a), gr["nonce"].as_u64().unwrap(), "{what}: nonce");
            if gr["hasCode"].as_bool().unwrap() || gr["balance"] != json!("0") {
                changed += 1;
            }
        }
    }
    // the table is not vacuous: many scenarios do change the state
    assert!(changed >= 15, "only {changed} events changed the state");
}

// ------------------------------------------------------------------------------------------
// activeExtensions.json

fn temp_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("quorum-extension-oracle-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn rich_contracts() -> PsiContracts {
    let mut m = sample_psi_contracts();
    // characters Go's json.Marshal escapes, an empty creation data (null) and a second contract
    let mut odd = sample_contract();
    odd.management_contract_address = Address::from_hex("0x5aaeb6053f3e94c9b9a09f33669435e7ef1beaed");
    odd.recipient_ptm_key = "a<b>c&d\u{2028}e\u{2029}f\"g\\h\ti\u{1}\u{7f}é€😀".to_string();
    odd.creation_data = Vec::new();
    let mut third = sample_contract();
    third.management_contract_address = Address::from_hex("0xfb6916095ca1df60bb79ce92ce3ea74c37c5d359");
    third.creation_data = (0u8..=255).collect();
    let psi = m.get_mut(&PrivateStateIdentifier("somekey".to_string())).unwrap();
    psi.insert(odd.management_contract_address, odd);
    psi.insert(third.management_contract_address, third);
    m.insert(PrivateStateIdentifier("empty".to_string()), BTreeMap::new());
    m
}

#[test]
fn rust_written_file_is_read_by_go_and_reverse() {
    if oracle_disabled("rust_written_file_is_read_by_go_and_reverse") {
        return;
    }
    let data = rich_contracts();

    // Rust writes, Go loads and prints; the printed JSON is the Go view of what it loaded
    let dir = temp_dir("rust-writes");
    JsonFileDataHandler::new(&dir).save(&data).unwrap();
    let go_view = oracle(&["datafile-load", dir.to_str().unwrap()], "");

    // Go writes the same data (the JSON of its own load as the input), the files are equal
    let gdir = temp_dir("go-writes");
    oracle(&["datafile-save", gdir.to_str().unwrap()], go_view.trim());
    let rust_bytes = std::fs::read(dir.join(EXTENSION_CONTRACT_DATA)).unwrap();
    let go_bytes = std::fs::read(gdir.join(EXTENSION_CONTRACT_DATA)).unwrap();
    assert_eq!(String::from_utf8_lossy(&rust_bytes), String::from_utf8_lossy(&go_bytes));

    // Rust loads the Go written file: the same set
    assert_eq!(JsonFileDataHandler::new(&gdir).load().unwrap(), data);

    // and Go's view of Rust's data is the Rust marshalling of the loaded map without the wrapper
    let view: Value = serde_json::from_str(&go_view).unwrap();
    assert_eq!(view.as_object().unwrap().len(), data.len());

    // the old (unwrapped) format: Go and Rust load it the same way
    let odir = temp_dir("old-format");
    let old = marshal_old(&data[&PrivateStateIdentifier::default_psi()]);
    std::fs::write(odir.join(EXTENSION_CONTRACT_DATA), &old).unwrap();
    let go_old: Value = serde_json::from_str(&oracle(&["datafile-load", odir.to_str().unwrap()], "")).unwrap();
    let rust_old = JsonFileDataHandler::new(&odir).load().unwrap();
    assert_eq!(go_old.as_object().unwrap().keys().collect::<Vec<_>>(), vec!["private"]);
    assert_eq!(rust_old.len(), 1);
    assert_eq!(rust_old[&PrivateStateIdentifier::default_psi()], data[&PrivateStateIdentifier::default_psi()]);
    // Go's view of the old file is the JSON of the same contracts
    let go_contracts = go_old["private"].as_object().unwrap();
    assert_eq!(go_contracts.len(), rust_old[&PrivateStateIdentifier::default_psi()].len());

    // a missing file: both give the empty set under the default PSI
    let edir = temp_dir("missing");
    let go_empty: Value = serde_json::from_str(&oracle(&["datafile-load", edir.to_str().unwrap()], "")).unwrap();
    assert_eq!(go_empty, json!({"private": {}}));
    let rust_empty = JsonFileDataHandler::new(&edir).load().unwrap();
    assert_eq!(rust_empty.len(), 1);
    assert!(rust_empty[&PrivateStateIdentifier::default_psi()].is_empty());

    for d in [dir, gdir, odir, edir] {
        let _ = std::fs::remove_dir_all(d);
    }
}

fn marshal_old(m: &BTreeMap<Address, ExtensionContract>) -> String {
    // `{"psiContracts":{"private":X}}` -> X
    let mut one = PsiContracts::new();
    one.insert(PrivateStateIdentifier::default_psi(), m.clone());
    let s = marshal(&one);
    let inner = s.strip_prefix(r#"{"psiContracts":{"private":"#).and_then(|s| s.strip_suffix("}}")).unwrap();
    inner.to_string()
}

// ------------------------------------------------------------------------------------------
// the dump the fetcher produces: Go's bytes, and applying them

fn account_specs() -> Vec<Value> {
    let mut many = serde_json::Map::new();
    for i in 0u32..24 {
        let key = format!("0x{:064x}", (i as u128).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ (i as u128) << 70);
        // values with leading zeros, odd lengths and full words
        let val = match i % 4 {
            0 => format!("{:02x}", i + 1),
            1 => format!("0x00{:x}", 0x1000 + i),
            2 => format!("{:064x}", u128::MAX - i as u128),
            _ => "0".repeat(60) + "0abc",
        };
        many.insert(key, Value::String(val));
    }
    vec![
        json!({"address": "0x5aaeb6053f3e94c9b9a09f33669435e7ef1beaed", "balance": "22", "nonce": 3, "code": "6080",
               "storage": {"0x01": "0x0002", "0xff": "00000000000000000000000000000000000000000000000000000000000000ab"}, "flag": 0}),
        json!({"address": "0xfb6916095ca1df60bb79ce92ce3ea74c37c5d359", "balance": "1606938044258990275541962092341162602522202993782792835301376",
               "nonce": 18446744073709551615u64, "code": "60806040".repeat(80), "storage": Value::Object(many), "flag": 3,
               "pmHash": b64_hash(9)}),
        json!({"address": "0x2222222222222222222222222222222222222222", "balance": "5", "nonce": 0, "code": "", "storage": {}, "flag": 0}),
        json!({"address": "0xdbf03b407c01e7cd3cbea99509d93f8dddc8c6fb", "balance": "0", "nonce": 7, "code": "00",
               "storage": {"0x05": "0x00", "0x06": "0x07"}, "flag": 1, "pmHash": b64_hash(7)}),
    ]
}

#[test]
fn go_dump_equals_rust_dump_and_applies_to_the_same_root() {
    if oracle_disabled("go_dump_equals_rust_dump_and_applies_to_the_same_root") {
        return;
    }
    let specs = account_specs();
    let go: Vec<Value> = serde_json::from_str(&oracle(&["dump"], &Value::Array(specs.clone()).to_string())).unwrap();
    assert_eq!(go.len(), specs.len());

    let mut dumps_for_go = Vec::new();
    let mut rust_roots = Vec::new();
    for (sp, g) in specs.iter().zip(&go) {
        let addr = Address::from_hex(sp["address"].as_str().unwrap());
        let flag = sp["flag"].as_u64().unwrap();
        // the source state, built as Go built it
        let st = super::state_set::new_statedb();
        st.set_balance(&addr, &crate::privacy_extension::parse_decimal(sp["balance"].as_str().unwrap()).unwrap());
        st.set_nonce(&addr, sp["nonce"].as_u64().unwrap());
        st.set_code(&addr, quorum_common::bytes::hex2bytes(sp["code"].as_str().unwrap()));
        for (k, v) in sp["storage"].as_object().unwrap() {
            st.set_state(&addr, &Hash::from_hex(k), &Hash::from_hex(v.as_str().unwrap()));
        }
        let pm = if flag != 0 {
            let h = parse_b64(sp["pmHash"].as_str().unwrap());
            let pm = quorum_state::PrivacyMetadata { creation_tx_hash: h, privacy_flag: PrivacyFlagType(flag) };
            st.set_privacy_metadata(&addr, Some(pm.clone()));
            pm
        } else {
            quorum_state::PrivacyMetadata::default()
        };
        let root = st.commit(true).unwrap();
        assert_eq!(root.hex(), g["root"].as_str().unwrap(), "source state root of {}", sp["address"]);
        assert_eq!(st.get_storage_root(&addr).unwrap().hex(), g["storageRoot"].as_str().unwrap());

        // the dump: the same bytes
        let rust_dump = crate::state_fetcher::address_state_as_json(&st, &addr).unwrap();
        let go_dump = g["dump"].as_str().unwrap();
        assert_eq!(String::from_utf8(rust_dump).unwrap(), go_dump, "dump of {}", sp["address"]);

        // Go's dump applied in Rust
        let fresh = super::state_set::new_statedb();
        let accounts = crate::privacy_extension::parse_account_dump(go_dump.as_bytes()).unwrap();
        assert!(crate::privacy_extension::validate_accounts_exist(&[addr], &accounts));
        assert!(crate::privacy_extension::set_state(&fresh, &accounts, &pm, None));
        let applied = fresh.commit(true).unwrap();
        if flag == 0 {
            // a plain contract: the recipient's state is the source state
            assert_eq!(applied, root, "applied root of {}", sp["address"]);
        }
        rust_roots.push(applied);
        dumps_for_go.push((addr, go_dump.to_string(), flag, sp["pmHash"].as_str().map(String::from)));
    }

    // the Rust dump (the same bytes) applied by the Go handler gives the roots Rust got
    let events: Vec<Scenario> = dumps_for_go
        .iter()
        .enumerate()
        .map(|(i, (addr, dump, flag, _))| {
            let mut e = ev(100 + i as u8, dump.clone());
            e.extended = Box::leak(addr.hex().into_boxed_str());
            e.flag = *flag;
            Scenario { name: "go applies the dump", psi: "private", multitenant: false, events: vec![e] }
        })
        .collect();
    let applied: Vec<Value> = serde_json::from_str(&oracle(&["stateset"], &scenario_json(&events).to_string())).unwrap();
    for (i, a) in applied.iter().enumerate() {
        let r = &a["results"][0];
        assert_eq!(r["root"].as_str().unwrap(), rust_roots[i].hex(), "root after Go applied the dump of account {i}");
        assert!(r["hasCode"].as_bool().unwrap() || specs[i]["code"] == json!(""));
    }
}

/// KNOWN DIVERGENCE (reported): Go keeps balances as `big.Int`, so a share whose account has a
/// balance of 2^256 or more is applied (and committed) by Go; the Rust state holds `U256`, so the
/// setter rejects the share and the recipient's private state stays as it was. The only way to
/// get such a share is a hand made PTM payload (no EVM execution can create the balance).
#[test]
fn known_divergence_balance_of_257_bits_or_more() {
    if oracle_disabled("known_divergence_balance_of_257_bits_or_more") {
        return;
    }
    let scs: Vec<Scenario> = [("2^256", "115792089237316195423570985008687907853269984665640564039457584007913129639936"), ("2^300", "2037035976334486086268445688409378161051468393665936250636140449354381299763336706183397376")]
        .iter()
        .enumerate()
        .map(|(i, (name, bal))| Scenario { name, psi: "private", multitenant: false, events: vec![ev(200 + i as u8, dump(A, bal, "1", "03", ""))] })
        .collect();
    let go: Vec<Value> = serde_json::from_str(&oracle(&["stateset"], &scenario_json(&scs).to_string())).unwrap();
    for (sc, g) in scs.iter().zip(&go) {
        let r = &g["results"][0];
        assert!(r["hasCode"].as_bool().unwrap(), "Go applies the {} balance", sc.name);
        // Rust: the share is dropped
        let accounts = crate::privacy_extension::parse_account_dump(sc.events[0].state_json.as_bytes()).unwrap();
        let st = super::state_set::new_statedb();
        assert!(!crate::privacy_extension::set_state(&st, &accounts, &quorum_state::PrivacyMetadata::default(), None));
    }
}
