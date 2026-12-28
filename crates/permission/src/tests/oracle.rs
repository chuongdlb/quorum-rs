//! Differential tests against the Go permission package (rules 10/11): the same scenario runs on
//! GoQuorum's `permission` package (`tests/oracle_pkg/zz_oracle_test.go`, added to the package with
//! `go test -overlay`, the Go checkout is not touched) and on the Rust crate, and the results are
//! compared step by step: API results and errors, the permission caches after every block, the
//! allow/deny decisions, the errors of the real transaction pool, the node connection decisions.
//!
//! Constraint of the Go side: the Go simulated backend holds its lock while it applies a block, and
//! with the V2 model the block processing calls the permission contract through the same backend
//! (`core.IsV2Permission` in `ApplyTransaction`), so it deadlocks once permissions are enabled. V2
//! scenarios therefore send all their API transactions before the QIP714 block and then cross it with
//! empty blocks. (This is why Go's own `TestMain` runs the V1 model only.)

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use num_bigint::BigInt;
use quorum_common::hexutil::Big;
use quorum_common::{keccak256, Address, Bytes, U256};
use quorum_core::tx_pool::{TxPool, TxPoolChain, TxPoolConfig};
use quorum_ethapi::args::SendTxArgs;
use quorum_p2p::enode::parse_v4;
use quorum_types::{latest_signer_for_chain_id, sign_tx, Transaction};
use serde_json::{json, Value};

use super::ctrl::{permission_ctrl_on, Fx};
use super::sim::*;
use crate::hooks::{install_core_hooks, remove_core_hooks};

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
const GOQUORUM: &str = "/Users/henry/source/quorum";

pub const NAMES: [&str; 6] = ["g", "a1", "a2", "a3", "a4", "a5"];

pub fn key_of(name: &str) -> quorum_crypto::PrivateKey {
    quorum_crypto::to_ecdsa(keccak256(format!("permission-oracle-key-{name}").as_bytes()).as_bytes()).unwrap()
}

pub fn addr_of(name: &str) -> Address {
    quorum_crypto::pubkey_to_address(&key_of(name).public_key())
}

fn addr_arg(n: &str) -> Address {
    match n {
        "" | "create" => Address::default(),
        s if s.starts_with("0x") => s.parse().unwrap(),
        s => addr_of(s),
    }
}

pub fn oracle_disabled(test: &str) -> bool {
    if std::env::var("QUORUM_NO_GO_ORACLE").as_deref() == Ok("1") {
        eprintln!("SKIPPED {test}: QUORUM_NO_GO_ORACLE=1");
        return true;
    }
    false
}

/// The Go test binary of the `permission` package with the oracle file added (built once).
fn go_oracle_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/oracle_pkg/zz_oracle_test.go");
        // one binary per machine, replaced atomically by every process that builds it (no per-process leftovers)
        let out = std::env::temp_dir().join("permission-go-oracle-bin");
        let tmp_out = std::env::temp_dir().join(format!("permission-go-oracle-{}.tmp", std::process::id()));
        let overlay = std::env::temp_dir().join(format!("permission-go-overlay-{}.json", std::process::id()));
        let target = Path::new(GOQUORUM).join("permission/zz_oracle_test.go");
        std::fs::write(&overlay, format!("{{\"Replace\":{{{:?}:{:?}}}}}", target.to_str().unwrap(), src.to_str().unwrap())).unwrap();
        let path = format!("{}:{}", GO_BIN_DIR, std::env::var("PATH").unwrap_or_default());
        let st = Command::new("nice")
            .args(["-n", "15", "go", "test", "-c", "-p", "3", "-vet=off", "-overlay"])
            .arg(&overlay)
            .arg("-o")
            .arg(&tmp_out)
            .arg("./permission/")
            .current_dir(GOQUORUM)
            .env("PATH", path)
            .env("GOPATH", GOPATH)
            .env("GOCACHE", gocache_dir())
            .env("GOFLAGS", "-mod=readonly")
            .env("GOPROXY", "off")
            .output()
            .expect("go toolchain not found");
        assert!(st.status.success(), "building the Go permission oracle failed:\n{}", String::from_utf8_lossy(&st.stderr));
        let _ = std::fs::remove_file(&overlay);
        std::fs::rename(&tmp_out, &out).expect("installing the Go oracle binary");
        out
    })
}

fn run_go(name: &str, sc: &Value) -> Value {
    let dir = std::env::temp_dir().join(format!("permission-oracle-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (inp, outp) = (dir.join("scenario.json"), dir.join("result.json"));
    std::fs::write(&inp, serde_json::to_vec(sc).unwrap()).unwrap();
    let st = Command::new(go_oracle_bin())
        .args(["-test.run", "TestOracleScenario", "-test.count=1"])
        .env("ORACLE_SCENARIO", &inp)
        .env("ORACLE_OUT", &outp)
        .output()
        .expect("running the Go oracle");
    assert!(outp.exists(), "the Go oracle produced no result:\n{}\n{}", String::from_utf8_lossy(&st.stdout).lines().rev().take(40).collect::<Vec<_>>().join("\n"), String::from_utf8_lossy(&st.stderr));
    let v: Value = serde_json::from_slice(&std::fs::read(&outp).unwrap()).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    v
}

// ---------- the Rust side ----------

struct HooksGuard;
impl Drop for HooksGuard {
    fn drop(&mut self) {
        remove_core_hooks();
    }
}

fn unhex(s: &str) -> Vec<u8> {
    let s = s.trim_start_matches("0x");
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect()
}

fn arg_str(a: &Value) -> String {
    a.as_str().unwrap().to_string()
}

fn txa_of(n: &str) -> SendTxArgs {
    SendTxArgs { from: addr_arg(n), ..Default::default() }
}

fn api_result<T: std::fmt::Debug>(r: Result<T, quorum_rpc::Error>, f: impl Fn(T) -> Value) -> Value {
    match r {
        Ok(v) => json!({"ok": f(v)}),
        Err(e) => json!({"err": e.to_string()}),
    }
}

fn call_api(fx: &Fx, name: &str, a: &[Value]) -> Value {
    let api = &fx.api;
    let s = |i: usize| arg_str(&a[i]);
    let u = |i: usize| a[i].as_u64().unwrap() as u8;
    let b = |i: usize| a[i].as_bool().unwrap();
    let ad = |i: usize| addr_arg(&s(i));
    let tx = |i: usize| txa_of(&s(i));
    let st = |v: String| json!(v);
    match name {
        "addOrg" => api_result(api.add_org(s(0), s(1), ad(2), tx(3)), st),
        "addSubOrg" => api_result(api.add_sub_org(s(0), s(1), s(2), tx(3)), st),
        "approveOrg" => api_result(api.approve_org(s(0), s(1), ad(2), tx(3)), st),
        "updateOrgStatus" => api_result(api.update_org_status(s(0), u(1), tx(2)), st),
        "addNode" => api_result(api.add_node(s(0), s(1), tx(2)), st),
        "updateNodeStatus" => api_result(api.update_node_status(s(0), s(1), u(2), tx(3)), st),
        "approveOrgStatus" => api_result(api.approve_org_status(s(0), u(1), tx(2)), st),
        "assignAdminRole" => api_result(api.assign_admin_role(s(0), ad(1), s(2), tx(3)), st),
        "approveAdminRole" => api_result(api.approve_admin_role(s(0), ad(1), tx(2)), st),
        "addNewRole" => api_result(api.add_new_role(s(0), s(1), u(2), b(3), b(4), tx(5)), st),
        "removeRole" => api_result(api.remove_role(s(0), s(1), tx(2)), st),
        "addAccountToOrg" => api_result(api.add_account_to_org(ad(0), s(1), s(2), tx(3)), st),
        "changeAccountRole" => api_result(api.change_account_role(ad(0), s(1), s(2), tx(3)), st),
        "updateAccountStatus" => api_result(api.update_account_status(s(0), ad(1), u(2), tx(3)), st),
        "recoverBlackListedNode" => api_result(api.recover_black_listed_node(s(0), s(1), tx(2)), st),
        "approveBlackListedNodeRecovery" => api_result(api.approve_black_listed_node_recovery(s(0), s(1), tx(2)), st),
        "recoverBlackListedAccount" => api_result(api.recover_black_listed_account(s(0), ad(1), tx(2)), st),
        "approveBlackListedAccountRecovery" => api_result(api.approve_black_listed_account_recovery(s(0), ad(1), tx(2)), st),
        other => panic!("unknown API method {other}"),
    }
}

fn dump(fx: &Fx) -> Value {
    let core = fx.core();
    let names: std::collections::HashMap<Address, &str> = NAMES.iter().map(|n| (addr_of(n), *n)).collect();
    let mut orgs: Vec<Value> = core
        .org_info_map()
        .get_org_list()
        .iter()
        .map(|o| {
            let mut sub = o.sub_org_list.clone().unwrap_or_default();
            sub.sort();
            json!({"orgId": o.org_id, "fullOrgId": o.full_org_id, "parent": o.parent_org_id, "ultimate": o.ultimate_parent, "level": o.level.to_string(), "sub": sub, "status": o.status.0})
        })
        .collect();
    let mut roles: Vec<Value> = core
        .role_info_map()
        .get_role_list()
        .iter()
        .map(|r| json!({"orgId": r.org_id, "roleId": r.role_id, "voter": r.is_voter, "admin": r.is_admin, "access": r.access.0, "active": r.active}))
        .collect();
    let mut nodes: Vec<Value> = core.node_info_map().get_node_list().iter().map(|n| json!({"orgId": n.org_id, "url": n.url, "status": n.status.0})).collect();
    let mut accts: Vec<Value> = core
        .acct_info_map()
        .get_acct_list()
        .iter()
        .map(|a| {
            let n = names.get(&a.acct_id).map(|s| s.to_string()).unwrap_or_else(|| format!("{:#x}", a.acct_id).to_lowercase());
            json!({"acct": n, "orgId": a.org_id, "roleId": a.role_id, "admin": a.is_org_admin, "status": a.status.0})
        })
        .collect();
    let key = |l: &mut Vec<Value>, f: &[&str]| {
        l.sort_by_key(|v| f.iter().map(|k| v[*k].to_string().trim_matches('"').to_string()).collect::<Vec<_>>());
    };
    key(&mut orgs, &["orgId"]);
    key(&mut roles, &["orgId", "roleId"]);
    key(&mut nodes, &["orgId", "url"]);
    key(&mut accts, &["acct"]);
    json!({"orgs": orgs, "roles": roles, "nodes": nodes, "accts": accts, "enabled": core.permissions_enabled()})
}

fn settle(fx: &Fx) -> Value {
    let mut last = dump(fx);
    let mut stable = 0;
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
        let cur = dump(fx);
        if cur == last {
            stable += 1;
            if stable >= 12 {
                break;
            }
        } else {
            stable = 0;
            last = cur;
        }
    }
    dump(fx)
}

fn run_rust(sc: &Value) -> Value {
    let v2 = sc["model"] == "v2";
    let keys: Vec<_> = NAMES.iter().skip(1).map(|n| key_of(n)).collect();
    let qip714 = sc["qip714"].as_u64();
    let transition = sc["transition"].as_u64();
    let is_quorum = sc["isQuorum"].as_bool().unwrap_or(false);
    let (sim, _others) = build_sim_chain(
        |cfg| {
            cfg.is_quorum = is_quorum;
            if let Some(n) = qip714 {
                cfg.qip714_block = Some(U256::from(n));
            }
            if let Some(n) = transition {
                cfg.transitions = vec![quorum_params::Transition { block: Some(U256::from(n)), enhanced_permissioning_enabled: Some(true), ..Default::default() }];
            }
        },
        Some(key_of("g")),
        &keys,
    );
    let sim = Arc::new(sim);
    assert_eq!(sim.guardian, addr_of("g"));
    let fx = permission_ctrl_on(sim.clone(), v2, true);
    fx.ctrl.after_start().expect("AfterStart");
    fx.ctrl.populate_init_permissions(100, 100, 100, 100).expect("populateInitPermissions");
    install_core_hooks(fx.core());
    let _hooks = HooksGuard;
    let chain = sim.backend.chain.clone();
    // The default journal path is relative to the current directory (which is the crate
    // directory under `cargo test`); Go resolves it inside the node datadir. Give every
    // scenario its own temporary journal so tests never write into the repository and
    // parallel oracle tests cannot share or rotate one file.
    let journal = std::env::temp_dir().join(format!("permission-oracle-journal-{}-{:x}", std::process::id(), rand_u64()));
    let mut pool_cfg = TxPoolConfig::default();
    pool_cfg.journal = journal.to_string_lossy().into_owned();
    let pool = TxPool::new(pool_cfg, chain.config().clone(), chain.clone() as Arc<dyn TxPoolChain>);
    let signer = latest_signer_for_chain_id(Some(sim.chain_id));

    let datadir = std::env::temp_dir().join(format!("permission-oracle-datadir-{}-{:x}", std::process::id(), rand_u64()));
    std::fs::create_dir_all(&datadir).unwrap();
    for (field, file) in [("permissioned", "permissioned-nodes.json"), ("disallowed", "disallowed-nodes.json")] {
        if let Some(l) = sc[field].as_array() {
            if !l.is_empty() {
                std::fs::write(datadir.join(file), serde_json::to_vec(l).unwrap()).unwrap();
            }
        }
    }
    let node_fn = fx.ctrl.node_permissioned_fn();

    let mut results = vec![];
    for (i, st) in sc["steps"].as_array().unwrap().iter().enumerate() {
        let op = st["op"].as_str().unwrap();
        let mut r = json!({"i": i, "op": op});
        let o = r.as_object_mut().unwrap();
        match op {
            "api" => {
                let args = st["args"].as_array().cloned().unwrap_or_default();
                let res = call_api(&fx, st["name"].as_str().unwrap(), &args);
                for (k, v) in res.as_object().unwrap() {
                    o.insert(k.clone(), v.clone());
                }
                sim.backend.commit();
                o.insert("dump".into(), settle(&fx));
            }
            "chain" => {
                for _ in 0..st["blocks"].as_u64().unwrap() {
                    sim.backend.commit();
                }
                o.insert("head".into(), json!(chain.current_block().number_u64()));
                o.insert("dump".into(), settle(&fx));
            }
            "pool" => {
                let from = st["from"].as_str().unwrap();
                let to = st["to"].as_str().unwrap_or("");
                let value = U256::from(st["value"].as_u64().unwrap_or(0));
                let data = st["data"].as_str().map(|d| unhex(d)).unwrap_or_default();
                let gas = st["gas"].as_u64().unwrap_or(1_000_000);
                let nonce = pool.nonce(&addr_arg(from));
                let tx = if to == "create" {
                    Transaction::new_contract_creation(nonce, value, gas, U256::ZERO, data)
                } else {
                    Transaction::new_transaction(nonce, addr_arg(to), value, gas, U256::ZERO, data)
                };
                let stx = sign_tx(&tx, &*signer, &key_of(from)).unwrap();
                let r = pool.add_local(Arc::new(stx));
                o.insert("err".into(), match r {
                    Ok(()) => Value::Null,
                    Err(e) => json!(e.to_string()),
                });
            }
            "allowed" => {
                let to = st["to"].as_str().unwrap_or("");
                let to_addr = if to == "create" { None } else { Some(addr_arg(to)) };
                let data: Option<Vec<u8>> = st["data"].as_str().map(|d| unhex(d));
                let value = st["value"].as_u64().unwrap_or(0);
                let txa = SendTxArgs {
                    from: addr_arg(st["from"].as_str().unwrap()),
                    to: to_addr,
                    data: data.clone().map(Bytes),
                    value: if value != 0 { Some(Big(BigInt::from(value))) } else { None },
                    ..Default::default()
                };
                o.insert("api".into(), json!(fx.api.transaction_allowed(txa.clone())));
                let core_r = fx.core().check_account_permission(&txa.from, to_addr.as_ref(), &U256::from(value), data.as_deref(), st["gas"].as_u64().unwrap_or(0), &U256::ZERO);
                o.insert("core".into(), match core_r {
                    Ok(()) => Value::Null,
                    Err(e) => json!(e),
                });
                o.insert("admin".into(), json!(fx.core().check_if_admin_account(&txa.from)));
            }
            "node" => match parse_v4(st["url"].as_str().unwrap()) {
                Err(e) => {
                    o.insert("err".into(), json!(e.to_string()));
                }
                Ok(n) => {
                    let current = parse_v4(super::ctrl::NODE1).unwrap().id().to_string();
                    let dir = st["direction"].as_str().filter(|d| !d.is_empty()).unwrap_or("INCOMING");
                    o.insert("allowed".into(), json!(node_fn(&n, &n.id().to_string(), &current, datadir.to_str().unwrap(), dir)));
                    o.insert("txn".into(), json!(fx.core().validate_node_for_txn(&n.id(), &addr_arg(st["from"].as_str().unwrap_or("")))));
                }
            },
            "dump" => {
                o.insert("dump".into(), dump(&fx));
            }
            other => panic!("unknown step {other}"),
        }
        results.push(r);
    }
    let _ = std::fs::remove_dir_all(&datadir);
    let _ = std::fs::remove_file(&journal);
    let _ = std::fs::remove_file(format!("{}.new", journal.display()));
    json!({"results": results})
}

/// Runs the scenario on both sides and compares every step.
pub fn compare(name: &str, sc: Value) {
    if oracle_disabled(name) {
        return;
    }
    let go = run_go(name, &sc);
    let rust = run_rust(&sc);
    let (g, r) = (go["results"].as_array().unwrap(), rust["results"].as_array().unwrap());
    assert_eq!(g.len(), r.len(), "{name}: number of results");
    for (gs, rs) in g.iter().zip(r.iter()) {
        let (mut gs, mut rs) = (gs.clone(), rs.clone());
        // Go returns ("", err) where Rust has an `Err`: `ok` only counts without an error
        for v in [&mut gs, &mut rs] {
            let o = v.as_object_mut().unwrap();
            if o.get("err").map(|e| e.is_null()).unwrap_or(false) {
                o.remove("err");
            }
            if o.contains_key("err") {
                o.remove("ok");
            }
        }
        if gs != rs {
            let mut diffs = vec![];
            for k in gs.as_object().unwrap().keys().chain(rs.as_object().unwrap().keys()) {
                if k == "dump" {
                    for (dk, gv) in gs["dump"].as_object().unwrap_or(&Default::default()) {
                        if rs["dump"].get(dk) != Some(gv) {
                            diffs.push(format!("dump.{dk}:\n    go:   {gv}\n    rust: {}", rs["dump"].get(dk).cloned().unwrap_or(Value::Null)));
                        }
                    }
                } else if gs.get(k) != rs.get(k) {
                    diffs.push(format!("{k}: go {} / rust {}", gs.get(k).cloned().unwrap_or(Value::Null), rs.get(k).cloned().unwrap_or(Value::Null)));
                }
            }
            diffs.dedup();
            panic!("{name}: step {} ({}) differs\n{}", gs["i"], gs["op"], diffs.join("\n"));
        }
    }
}

// ---------- scenarios ----------

const N1: &str = super::ctrl::NODE1;
const N2: &str = super::ctrl::NODE2;
const N3: &str = super::ctrl::NODE3;
const ORG: &str = "NETWORK_ADMIN";

fn api(name: &str, args: Value) -> Value {
    json!({"op": "api", "name": name, "args": args})
}

fn allowed(from: &str, to: &str, data: Option<&str>, value: u64) -> Value {
    let mut v = json!({"op": "allowed", "from": from, "to": to, "value": value});
    if let Some(d) = data {
        v["data"] = json!(d);
    }
    v
}

fn pool(from: &str, to: &str, data: Option<&str>, value: u64) -> Value {
    let mut v = json!({"op": "pool", "from": from, "to": to, "value": value, "decoded": true});
    if let Some(d) = data {
        v["data"] = json!(d);
    }
    v
}

fn node(url: &str, from: &str) -> Value {
    json!({"op": "node", "url": url, "from": from})
}

/// the access types 0..=7 as roles of the network admin org, one account each (a1..a5 take five)
fn roles_and_accounts() -> Vec<Value> {
    let mut s = vec![];
    for (i, acct) in [(0, "a1"), (1, "a2"), (2, "a3"), (3, "a4"), (4, "a5")] {
        s.push(api("addNewRole", json!([ORG, format!("R{i}"), i, false, false, "g"])));
        s.push(api("addAccountToOrg", json!([acct, ORG, format!("R{i}"), "g"])));
    }
    s
}

/// every account against value transfer, call and deploy
fn probes(model_v2: bool) -> Vec<Value> {
    let mut s = vec![];
    let call = Some("0x43d3e767000000000000000000000000000000000000000000000000000000000000000a");
    for acct in ["g", "a1", "a2", "a3", "a4", "a5"] {
        s.push(allowed(acct, "a3", None, 1));
        s.push(allowed(acct, "a3", call, 0));
        s.push(allowed(acct, "create", call, 0));
        s.push(pool(acct, "a3", None, 1));
        s.push(pool(acct, "a3", call, 0));
        s.push(pool(acct, "create", call, 0));
    }
    let _ = model_v2;
    s
}

fn steps(parts: Vec<Vec<Value>>) -> Vec<Value> {
    parts.into_iter().flatten().collect()
}

/// V2 (the EEA access types 4..7 and the account/org/node checks) with permissions switching on at
/// block 20: before the switch everything is allowed, after it the account rights apply.
#[test]
fn diff_v2_enforcement_qip714_switch() {
    let sc = json!({"model": "v2", "isQuorum": true, "qip714": 20, "steps": steps(vec![
        roles_and_accounts(),
        vec![api("addNode", json!([ORG, N2, "g"])), api("addOrg", json!(["ORG1", N3, "a5", "g"])), api("approveOrg", json!(["ORG1", N3, "a5", "g"]))],
        probes(true),
        vec![json!({"op": "chain", "blocks": 20})],
        probes(true),
        vec![node(N1, "g"), node(N2, "g"), node(N3, "g"), node(N2, "a1")],
    ])});
    compare("v2_switch", sc);
}

/// V1: permissions on once the network is booted and the QIP714 block is reached.
#[test]
fn diff_v1_enforcement_qip714_switch() {
    let sc = json!({"model": "v1", "isQuorum": true, "qip714": 20, "steps": steps(vec![
        roles_and_accounts(),
        vec![api("addNode", json!([ORG, N2, "g"])), api("addOrg", json!(["ORG1", N3, "a5", "g"])), api("approveOrg", json!(["ORG1", N3, "a5", "g"]))],
        probes(false),
        vec![json!({"op": "chain", "blocks": 20})],
        probes(false),
        vec![node(N1, "g"), node(N2, "g"), node(N3, "g"), node(N2, "a1")],
    ])});
    compare("v1_switch", sc);
}

/// V1 without a QIP714 block: permissions are on from the start, the API keeps working.
#[test]
fn diff_v1_enforcement_no_qip714_block() {
    let sc = json!({"model": "v1", "isQuorum": true, "steps": steps(vec![
        roles_and_accounts(),
        vec![api("updateAccountStatus", json!([ORG, "a2", 1, "g"])), api("addNode", json!([ORG, N2, "g"]))],
        probes(false),
        vec![node(N1, "g"), node(N2, "g")],
    ])});
    compare("v1_no_block", sc);
}

/// The `enhancedPermissioningEnabled` transition (the "aka QIP714Block" flag of the chain
/// configuration) switches permissions on at the transition block when `qip714Block` is set (far away).
#[test]
fn diff_v2_enhanced_permissioning_transition() {
    let sc = json!({"model": "v2", "isQuorum": true, "qip714": 100000, "transition": 18, "steps": steps(vec![
        roles_and_accounts(),
        probes(true),
        vec![json!({"op": "chain", "blocks": 18})],
        probes(true),
    ])});
    compare("v2_transition", sc);
}

/// Without IsQuorum the pool does not consult permissions (Go: `if pool.chainconfig.IsQuorum`).
#[test]
fn diff_v2_pool_without_is_quorum() {
    let sc = json!({"model": "v2", "isQuorum": false, "qip714": 20, "steps": steps(vec![
        roles_and_accounts(),
        vec![json!({"op": "chain", "blocks": 20})],
        probes(true),
    ])});
    compare("v2_not_quorum", sc);
}

/// A tour through every API call, with the validation errors, on both models. Every step commits a
/// block, so the event watchers of Go and Rust update the caches; the caches are compared after each.
fn tour(model: &str) -> Value {
    let org1 = "ORG1";
    let n4 = super::ctrl::NODE4;
    let s = vec![
        // org lifecycle
        api("addOrg", json!([org1, N3, "a1", "a5"])),                  // not an admin
        api("addOrg", json!([org1, N3, "a1", "g"])),
        api("addOrg", json!([org1, N3, "a1", "g"])),                   // pending approval
        api("approveOrg", json!(["XYZ", N3, "a1", "g"])),              // nothing to approve
        api("approveOrg", json!([org1, N3, "a1", "g"])),
        api("addSubOrg", json!([org1, "SUB1", "", "a1"])),
        api("addSubOrg", json!([org1, "SUB.1", "", "a1"])),            // special characters
        api("addSubOrg", json!([org1, "", "", "a1"])),                 // invalid input
        api("addSubOrg", json!(["NOORG", "SUB2", "", "g"])),
        api("updateOrgStatus", json!([org1, 1, "g"])),
        api("approveOrgStatus", json!([org1, 1, "g"])),
        api("updateOrgStatus", json!([org1, 2, "g"])),
        api("approveOrgStatus", json!([org1, 2, "g"])),
        // roles and accounts
        api("addNewRole", json!([org1, "ROLE1", 3, false, false, "a1"])),
        api("addNewRole", json!([org1, "ROLE1", 3, false, false, "a1"])),
        api("addNewRole", json!([org1, "ROLE2", 9, false, false, "a1"])),  // invalid access
        api("addAccountToOrg", json!(["a2", org1, "ROLE1", "a1"])),
        api("addAccountToOrg", json!(["a2", org1, "ROLE1", "a1"])),
        api("addAccountToOrg", json!(["a3", org1, "NOROLE", "a1"])),
        api("removeRole", json!([org1, "ROLE1", "a1"])),               // accounts linked
        api("addNewRole", json!([org1, "ROLE3", 1, true, false, "a1"])),
        api("changeAccountRole", json!(["a2", org1, "ROLE3", "a1"])),
        api("removeRole", json!([org1, "ROLE1", "a1"])),
        api("assignAdminRole", json!([org1, "a3", "ORG_ADMIN_ROLE", "g"])),
        api("approveAdminRole", json!([org1, "a3", "g"])),
        api("updateAccountStatus", json!([org1, "a2", 1, "a1"])),
        api("updateAccountStatus", json!([org1, "a2", 2, "a1"])),
        api("updateAccountStatus", json!([org1, "a2", 3, "a1"])),
        api("updateAccountStatus", json!([org1, "a2", 2, "a1"])),      // blacklisted
        api("recoverBlackListedAccount", json!([org1, "a2", "a1"])),
        api("approveBlackListedAccountRecovery", json!([org1, "a2", "g"])),
        // nodes
        api("addNode", json!([org1, N2, "a1"])),
        api("addNode", json!([org1, N2, "a1"])),                       // exists
        api("addNode", json!([org1, "enode://bad@127.0.0.1:1", "a1"])),
        api("addNode", json!([org1, super::ctrl::NODE4_HOST, "a1"])),
        api("addNode", json!([org1, n4, "a1"])),
        api("updateNodeStatus", json!([org1, N2, 1, "a1"])),
        api("updateNodeStatus", json!([org1, N2, 2, "a1"])),
        api("updateNodeStatus", json!([org1, N2, 3, "a1"])),
        api("updateNodeStatus", json!([org1, N2, 2, "a1"])),           // blacklisted
        api("recoverBlackListedNode", json!([org1, N2, "a1"])),
        api("approveBlackListedNodeRecovery", json!([org1, N2, "g"])),
        node(N2, "a1"),
        node(n4, "a1"),
        node(N1, "g"),
        allowed("a1", "g", None, 1),
        allowed("a3", "g", None, 1),
        allowed("a2", "g", None, 1),
    ];
    let _ = org1;
    json!({"model": model, "isQuorum": true, "qip714": 100000, "steps": s})
}

#[test]
fn diff_v1_api_tour() {
    compare("v1_tour", tour("v1"));
}

#[test]
fn diff_v2_api_tour() {
    compare("v2_tour", tour("v2"));
}

// ---------- permission-config.json: the same accept/reject as Go ----------

fn run_go_config(files: &[Vec<u8>]) -> Vec<Value> {
    let dir = std::env::temp_dir().join(format!("permission-oracle-config-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (inp, outp) = (dir.join("configs.json"), dir.join("result.json"));
    let hexed: Vec<String> = files.iter().map(|f| f.iter().map(|b| format!("{b:02x}")).collect()).collect();
    std::fs::write(&inp, serde_json::to_vec(&hexed).unwrap()).unwrap();
    let st = Command::new(go_oracle_bin())
        .args(["-test.run", "TestOracleConfig", "-test.count=1"])
        .env("ORACLE_CONFIGS", &inp)
        .env("ORACLE_OUT", &outp)
        .output()
        .expect("running the Go oracle");
    assert!(outp.exists(), "the Go oracle produced no result:\n{}", String::from_utf8_lossy(&st.stdout).lines().rev().take(40).collect::<Vec<_>>().join("\n"));
    let v: Value = serde_json::from_slice(&std::fs::read(&outp).unwrap()).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    v.as_array().unwrap().clone()
}

fn rust_config(blob: &[u8]) -> Value {
    match crate::config::parse_permission_config_bytes(blob) {
        Err(e) => json!({"err": e}),
        Ok(c) => {
            let a = |x: &Address| format!("{x:#x}").to_lowercase();
            json!({"ok": {
                "model": c.permissions_model, "upgr": a(&c.upgrdable_address), "interf": a(&c.interface_address), "impl": a(&c.impl_address),
                "node": a(&c.node_mgr_address), "acct": a(&c.account_mgr_address), "role": a(&c.role_mgr_address), "voter": a(&c.voter_mgr_address),
                "org": a(&c.org_mgr_address), "nwOrg": c.nw_admin_org, "nwRole": c.nw_admin_role, "orgRole": c.org_admin_role,
                "accounts": c.accounts.clone().unwrap_or_default().iter().map(a).collect::<Vec<_>>(),
                "depth": c.sub_org_depth.map(|d| d.to_string()).unwrap_or_default(), "breadth": c.sub_org_breadth.map(|d| d.to_string()).unwrap_or_default(),
            }})
        }
    }
}

const ADDR: [&str; 9] = [
    "0x1932c48b2bf8102ba33b4a6b545c32236e342f34",
    "0x4d3f5e3d3f0d0f6e7c0e3b4f8e8a6a5b8e9d0c11",
    "0x9d13c6d3afe1721beef56b55d303b09e021e27ab",
    "0x1349f3e1b8d71effb47b840594ff27da7e603d17",
    "0xed9d02e382b34818e88b88a309c7fe71e65f419d",
    "0x0fbdc686b912d7722dc86510934589e0aaf3b55a",
    "0x9186eb3d20cbd1f5f992a950d808c4495153abd5",
    "0x0638e1574728b6d862dd5d3a3e0942c3be47d996",
    "0xae9bc6cd5145e67fbd1887a5145271fd182f0ee7",
];

/// a configuration as an operator writes it, with every field replaceable
fn cfg_text(model: &str, extra: &[(&str, &str)], drop: &[&str]) -> String {
    let mut f: Vec<(String, String)> = vec![
        ("permissionModel".into(), format!("\"{model}\"")),
        ("upgrdableAddress".into(), format!("\"{}\"", ADDR[0])),
        ("interfaceAddress".into(), format!("\"{}\"", ADDR[1])),
        ("implAddress".into(), format!("\"{}\"", ADDR[2])),
        ("nodeMgrAddress".into(), format!("\"{}\"", ADDR[3])),
        ("accountMgrAddress".into(), format!("\"{}\"", ADDR[4])),
        ("roleMgrAddress".into(), format!("\"{}\"", ADDR[5])),
        ("voterMgrAddress".into(), format!("\"{}\"", ADDR[6])),
        ("orgMgrAddress".into(), format!("\"{}\"", ADDR[7])),
        ("nwAdminOrg".into(), "\"NETWORK_ADMIN_ORG\"".into()),
        ("nwAdminRole".into(), "\"NETWORK_ADMIN_ROLE\"".into()),
        ("orgAdminRole".into(), "\"ORG_ADMIN_ROLE\"".into()),
        ("accounts".into(), format!("[\"{}\",\"{}\"]", ADDR[8], ADDR[4])),
        ("subOrgDepth".into(), "4".into()),
        ("subOrgBreadth".into(), "4".into()),
    ];
    for (k, v) in extra {
        match f.iter_mut().find(|(n, _)| n == k) {
            Some(e) => e.1 = v.to_string(),
            None => f.push((k.to_string(), v.to_string())),
        }
    }
    f.retain(|(k, _)| !drop.contains(&k.as_str()));
    format!("{{\n  {}\n}}\n", f.iter().map(|(k, v)| format!("\"{k}\": {v}")).collect::<Vec<_>>().join(",\n  "))
}

fn config_corpus() -> Vec<(String, Vec<u8>)> {
    let t = |n: &str, s: String| (n.to_string(), s.into_bytes());
    let mut c = vec![
        t("v1", cfg_text("v1", &[], &[])),
        t("v2", cfg_text("v2", &[], &[])),
        t("model upper case", cfg_text("V2", &[], &[])),
        t("model mixed case", cfg_text("V1", &[], &[])),
        t("model padded", cfg_text(" v1", &[], &[])),
        t("model empty", cfg_text("", &[], &[])),
        t("model v3", cfg_text("v3", &[], &[])),
        t("model absent", cfg_text("v1", &[], &["permissionModel"])),
        t("model number", cfg_text("v1", &[("permissionModel", "1")], &[])),
        t("model null", cfg_text("v1", &[("permissionModel", "null")], &[])),
        t("depth string", cfg_text("v1", &[("subOrgDepth", "\"4\"")], &[])),
        t("depth float", cfg_text("v1", &[("subOrgDepth", "4.5")], &[])),
        t("depth exponent", cfg_text("v1", &[("subOrgDepth", "1e2")], &[])),
        t("depth integer exponent", cfg_text("v1", &[("subOrgDepth", "4E0")], &[])),
        t("depth negative", cfg_text("v1", &[("subOrgDepth", "-1")], &[])),
        t("depth zero", cfg_text("v1", &[("subOrgDepth", "0")], &[])),
        t("depth null", cfg_text("v1", &[("subOrgDepth", "null")], &[])),
        t("depth absent", cfg_text("v1", &[], &["subOrgDepth"])),
        t("breadth absent", cfg_text("v1", &[], &["subOrgBreadth"])),
        t("breadth zero", cfg_text("v1", &[("subOrgBreadth", "0")], &[])),
        t("depth huge", cfg_text("v1", &[("subOrgDepth", "123456789012345678901234567890")], &[])),
        t("depth leading zero", cfg_text("v1", &[("subOrgDepth", "04")], &[])),
        t("depth true", cfg_text("v1", &[("subOrgDepth", "true")], &[])),
        t("depth object", cfg_text("v1", &[("subOrgDepth", "{}")], &[])),
        t("depth array", cfg_text("v1", &[("subOrgDepth", "[]")], &[])),
        t("depth array of number", cfg_text("v1", &[("subOrgDepth", "[4]")], &[])),
        t("breadth string", cfg_text("v1", &[("subOrgBreadth", "\"4\"")], &[])),
        t("breadth float", cfg_text("v1", &[("subOrgBreadth", "4.5")], &[])),
        t("breadth true", cfg_text("v1", &[("subOrgBreadth", "true")], &[])),
        t("breadth null", cfg_text("v1", &[("subOrgBreadth", "null")], &[])),
        t("breadth exponent", cfg_text("v1", &[("subOrgBreadth", "1e1")], &[])),
        t("breadth object", cfg_text("v1", &[("subOrgBreadth", "{}")], &[])),
        t("breadth negative", cfg_text("v1", &[("subOrgBreadth", "-3")], &[])),
        t("depth bad then breadth bad", cfg_text("v1", &[("subOrgDepth", "\"x\""), ("subOrgBreadth", "\"y\"")], &[])),
        t("breadth bad after depth float", cfg_text("v1", &[("subOrgDepth", "2.5"), ("subOrgBreadth", "\"y\"")], &[])),
        t("accounts empty", cfg_text("v1", &[("accounts", "[]")], &[])),
        t("accounts absent", cfg_text("v1", &[], &["accounts"])),
        t("accounts null", cfg_text("v1", &[("accounts", "null")], &[])),
        t("accounts one", cfg_text("v1", &[("accounts", &format!("[\"{}\"]", ADDR[8]))], &[])),
        t("accounts not hex", cfg_text("v1", &[("accounts", "[\"0xzz9d02e382b34818e88b88a309c7fe71e65f419d\"]")], &[])),
        t("accounts short", cfg_text("v1", &[("accounts", "[\"0xed9d02e3\"]")], &[])),
        t("accounts no prefix", cfg_text("v1", &[("accounts", "[\"ed9d02e382b34818e88b88a309c7fe71e65f419d\"]")], &[])),
        t("accounts upper prefix", cfg_text("v1", &[("accounts", "[\"0Xed9d02e382b34818e88b88a309c7fe71e65f419d\"]")], &[])),
        t("accounts checksum case", cfg_text("v1", &[("accounts", "[\"0xED9D02E382B34818E88B88A309C7FE71E65F419D\"]")], &[])),
        t("accounts a number", cfg_text("v1", &[("accounts", "[5]")], &[])),
        t("accounts a string", cfg_text("v1", &[("accounts", &format!("\"{}\"", ADDR[8]))], &[])),
        t("accounts then bad field", cfg_text("v1", &[("accounts", "[\"0xzz\"]")], &[])),
        t("interface zero", cfg_text("v1", &[("interfaceAddress", "\"0x0000000000000000000000000000000000000000\"")], &[])),
        t("interface absent", cfg_text("v1", &[], &["interfaceAddress"])),
        t("interface bad", cfg_text("v1", &[("interfaceAddress", "\"0x123\"")], &[])),
        t("interface 0x only", cfg_text("v1", &[("interfaceAddress", "\"0x\"")], &[])),
        t("others absent", cfg_text("v1", &[], &["upgrdableAddress", "implAddress", "nodeMgrAddress", "accountMgrAddress", "roleMgrAddress", "voterMgrAddress", "orgMgrAddress"])),
        t("names absent", cfg_text("v1", &[], &["nwAdminOrg", "nwAdminRole", "orgAdminRole"])),
        t("names empty", cfg_text("v1", &[("nwAdminOrg", "\"\""), ("nwAdminRole", "\"\"")], &[])),
        t("name number", cfg_text("v1", &[("nwAdminOrg", "5")], &[])),
        t("name unicode", cfg_text("v1", &[("nwAdminOrg", "\"\\u00e9\\u4e2d\"")], &[])),
        t("name raw unicode", cfg_text("v1", &[("nwAdminOrg", "\"\u{e9}\u{4e2d}\u{1f600}\"")], &[])),
        t("name surrogate pair", cfg_text("v1", &[("nwAdminOrg", "\"\\ud83d\\ude00\"")], &[])),
        t("name lone high surrogate", cfg_text("v1", &[("nwAdminOrg", "\"\\ud800\"")], &[])),
        t("name lone low surrogate", cfg_text("v1", &[("nwAdminOrg", "\"\\udc00x\"")], &[])),
        t("name escapes", cfg_text("v1", &[("nwAdminOrg", "\"a\\n\\t\\\"\\\\\\/b\"")], &[])),
        t("name NUL escape", cfg_text("v1", &[("nwAdminOrg", "\"a\\u0000b\"")], &[])),
        t("name bad escape", cfg_text("v1", &[("nwAdminOrg", "\"a\\qb\"")], &[])),
        t("name raw control", cfg_text("v1", &[("nwAdminOrg", "\"a\tb\"")], &[])),
        t("key case", cfg_text("v1", &[], &[]).replace("permissionModel", "PermissionModel")),
        t("key upper", cfg_text("v1", &[], &[]).replace("subOrgDepth", "SUBORGDEPTH")),
        t("key duplicate", cfg_text("v1", &[("permissionModel", "\"v2\",\n  \"permissionModel\": \"v1\"")], &[])),
        t("key unicode escape", cfg_text("v1", &[], &["nwAdminOrg"]).replace("\"nwAdminRole\"", "\"nwAdminOr\\u0067\": \"X\",\n  \"nwAdminRole\"")),
        t("unknown keys", cfg_text("v1", &[("extra", "{\"a\":[1,2,{\"b\":null}]}"), ("another", "\"x\"")], &[])),
        t("kelvin sign key", cfg_text("v1", &[], &[]).replace("subOrgDepth", "subOrgDepth").replace("accounts", "accounts")),
        t("empty file", String::new()),
        t("whitespace", " \n\t ".to_string()),
        t("empty object", "{}".to_string()),
        t("array", "[]".to_string()),
        t("null", "null".to_string()),
        t("string", "\"x\"".to_string()),
        t("number", "5".to_string()),
        t("truncated", cfg_text("v1", &[], &[])[..120].to_string()),
        t("truncated after fields", {
            let s = cfg_text("v1", &[], &[]);
            s[..s.rfind(',').unwrap()].to_string()
        }),
        t("trailing comma", cfg_text("v1", &[], &[]).replace("\n}", ",\n}")),
        t("trailing garbage", format!("{}xx", cfg_text("v1", &[], &[]))),
        t("two objects", format!("{}{}", cfg_text("v1", &[], &[]), cfg_text("v2", &[], &[]))),
        t("trailing whitespace", format!("{}  \n\n", cfg_text("v1", &[], &[]))),
        t("line comment", format!("// comment\n{}", cfg_text("v1", &[], &[]))),
        t("single quotes", cfg_text("v1", &[], &[]).replace('"', "'")),
        t("missing colon", cfg_text("v1", &[], &[]).replacen("\": ", "\" ", 3)),
        t("crlf", cfg_text("v1", &[], &[]).replace('\n', "\r\n")),
        t("tabs", cfg_text("v1", &[], &[]).replace("  ", "\t")),
    ];
    let mut bom = vec![0xef, 0xbb, 0xbf];
    bom.extend(cfg_text("v1", &[], &[]).into_bytes());
    c.push(("utf8 bom".to_string(), bom));
    let mut invalid = cfg_text("v1", &[("nwAdminOrg", "\"AAAA\"")], &[]).into_bytes();
    let p = invalid.windows(4).position(|w| w == b"AAAA").unwrap();
    invalid[p + 1] = 0xff;
    c.push(("invalid utf-8 in a string".to_string(), invalid));
    let mut overlong = cfg_text("v1", &[("nwAdminOrg", "\"AAAA\"")], &[]).into_bytes();
    overlong[p] = 0xc0;
    overlong[p + 1] = 0x80;
    c.push(("overlong NUL in a string".to_string(), overlong));
    let mut cut = cfg_text("v1", &[("nwAdminOrg", "\"AAAA\"")], &[]).into_bytes();
    cut[p] = 0xe4;
    cut[p + 1] = 0xb8;
    c.push(("truncated sequence in a string".to_string(), cut));
    // nesting: Go's decoder stops at 10000 levels
    for depth in [100usize, 9999, 10000, 10001, 20000] {
        let nested = format!("{}1{}", "[".repeat(depth), "]".repeat(depth));
        c.push((format!("unknown key nested {depth}"), cfg_text("v1", &[("deep", &nested)], &[]).into_bytes()));
    }
    let nested_obj = format!("{}1{}", "{\"a\":".repeat(10001), "}".repeat(10001));
    c.push(("unknown key nested objects 10001".to_string(), cfg_text("v1", &[("deep", &nested_obj)], &[]).into_bytes()));
    // a long list of accounts
    let many: Vec<String> = (0..2000).map(|i| format!("\"0x{:040x}\"", i + 1)).collect();
    c.push(("2000 accounts".to_string(), cfg_text("v2", &[("accounts", &format!("[{}]", many.join(",")))], &[]).into_bytes()));
    c
}

#[test]
fn diff_permission_config_corpus() {
    if oracle_disabled("diff_permission_config_corpus") {
        return;
    }
    let corpus = config_corpus();
    let files: Vec<Vec<u8>> = corpus.iter().map(|(_, b)| b.clone()).collect();
    let go = run_go_config(&files);
    assert_eq!(go.len(), files.len());
    let mut bad = vec![];
    let (mut accepted, mut rejected) = (0, 0);
    for ((name, blob), g) in corpus.iter().zip(go.iter()) {
        let r = rust_config(blob);
        // a Go panic (nil depth/breadth) is a failed start, like an error
        let g_reject = g.get("err").is_some() || g.get("panic").is_some();
        let r_reject = r.get("err").is_some();
        let same = if g_reject || r_reject { g_reject == r_reject && (g.get("panic").is_some() || g.get("err") == r.get("err")) } else { g == &r };
        if g_reject {
            rejected += 1;
        } else {
            accepted += 1;
        }
        if !same {
            bad.push(format!("{name}: go {g} / rust {r}"));
        }
    }
    eprintln!("config corpus: {} files, Go accepted {accepted}, rejected {rejected}", corpus.len());
    assert!(bad.is_empty(), "{} of {} configurations differ:\n{}", bad.len(), corpus.len(), bad.join("\n"));
}
