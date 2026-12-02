//! Port of `tests/state_test_util.go`: runs the state tests of ethereum/tests.

use quorum_common::math::{bigint_to_u256, parse_big256};
use quorum_common::{keccak256, Address, Hash, UnprefixedAddress, UnprefixedHash, U256};
use quorum_core::evm::{new_evm_block_context, new_evm_tx_context};
use quorum_core::gaspool::GasPool;
use quorum_core::genesis::{alloc_from_value, GenesisAlloc};
use quorum_core::state_transition::apply_message;
use quorum_ethdb::rawdb;
use quorum_params::{ChainConfig, GENESIS_GAS_LIMIT};
use quorum_rlp::{encode_list, Encodable};
use quorum_state::{StateDatabase, StateDb};
use quorum_types::{AccessList, Header, Message};
use quorum_vm::evm::{Evm, StateHandle};
use quorum_vm::interpreter::Config as VmConfig;
use serde_json::Value;
use std::collections::BTreeMap;
use std::rc::Rc;
use quorum_state::snapshot::Tree;
use std::sync::Arc;

use crate::init::{forks, UnsupportedForkError};

/// StateTest checks transaction processing without block context.
/// See https://github.com/ethereum/EIPs/issues/176 for the test format specification.
#[derive(Debug)]
pub struct StateTest {
    json: StJson,
}

/// StateSubtest selects a specific configuration of a General State Test.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct StateSubtest {
    pub fork: String,
    pub index: usize,
}

#[derive(Debug)]
struct StJson {
    env: StEnv,
    pre: GenesisAlloc,
    tx: StTransaction,
    post: BTreeMap<String, Vec<StPostState>>,
}

#[derive(Debug)]
struct StPostState {
    root: Hash,
    logs: Hash,
    data: usize,
    gas: usize,
    value: usize,
}

#[derive(Debug)]
pub struct StEnv {
    pub coinbase: Address,
    pub difficulty: U256,
    pub gas_limit: u64,
    pub number: u64,
    pub timestamp: u64,
}

#[derive(Debug)]
struct StTransaction {
    gas_price: Option<U256>,
    nonce: u64,
    to: String,
    data: Vec<String>,
    access_lists: Option<Vec<Option<AccessList>>>,
    gas_limit: Vec<u64>,
    value: Vec<String>,
    private_key: Vec<u8>,
}

// ----------------------------------------------------------------------------- JSON helpers

pub fn field<'a>(o: &'a serde_json::Map<String, Value>, name: &str) -> Option<&'a Value> {
    let v = o.get(name).or_else(|| o.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v))?;
    if v.is_null() {
        None
    } else {
        Some(v)
    }
}

pub fn str_of<'a>(v: &'a Value, what: &str) -> Result<&'a str, String> {
    v.as_str().ok_or_else(|| format!("json: cannot unmarshal {} into {what}", kind(v)))
}

fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

pub fn hex_or_dec64(v: &Value, what: &str) -> Result<u64, String> {
    let s = str_of(v, what)?;
    quorum_common::math::HexOrDecimal64::unmarshal_text(s).map(|x| x.0).map_err(|e| e.to_string())
}

pub fn hex_or_dec256(v: &Value, what: &str) -> Result<U256, String> {
    let s = str_of(v, what)?;
    let n = quorum_common::math::HexOrDecimal256::unmarshal_text(s).map_err(|e| e.to_string())?;
    n.to_u256().ok_or_else(|| format!("negative integer {s}"))
}

pub fn hex_bytes(v: &Value, what: &str) -> Result<Vec<u8>, String> {
    let s = str_of(v, what)?;
    quorum_common::Bytes::unmarshal_text(s.as_bytes()).map(|b| b.0).map_err(|e| e.to_string())
}

fn required<'a>(o: &'a serde_json::Map<String, Value>, name: &str, typ: &str) -> Result<&'a Value, String> {
    field(o, name).ok_or_else(|| format!("missing required field '{name}' for {typ}"))
}

fn env_from(v: &Value) -> Result<StEnv, String> {
    let o = v.as_object().ok_or("json: cannot unmarshal non-object into stEnv")?;
    let cb = str_of(required(o, "currentCoinbase", "stEnv")?, "common.UnprefixedAddress")?;
    Ok(StEnv {
        coinbase: UnprefixedAddress::unmarshal_text(cb.as_bytes()).map_err(|e| e.to_string())?.0,
        difficulty: hex_or_dec256(required(o, "currentDifficulty", "stEnv")?, "math.HexOrDecimal256")?,
        gas_limit: hex_or_dec64(required(o, "currentGasLimit", "stEnv")?, "math.HexOrDecimal64")?,
        number: hex_or_dec64(required(o, "currentNumber", "stEnv")?, "math.HexOrDecimal64")?,
        timestamp: hex_or_dec64(required(o, "currentTimestamp", "stEnv")?, "math.HexOrDecimal64")?,
    })
}

fn tx_from(v: &Value) -> Result<StTransaction, String> {
    let o = v.as_object().ok_or("json: cannot unmarshal non-object into stTransaction")?;
    let arr = |name: &str| -> Result<Vec<&Value>, String> {
        match field(o, name) {
            None => Ok(Vec::new()),
            Some(Value::Array(a)) => Ok(a.iter().collect()),
            Some(other) => Err(format!("json: cannot unmarshal {} into Go struct field stTransaction.{name}", kind(other))),
        }
    };
    let mut access_lists = None;
    if let Some(a) = field(o, "accessLists") {
        let a = a.as_array().ok_or("json: cannot unmarshal non-array into accessLists")?;
        let mut v = Vec::new();
        for e in a {
            if e.is_null() {
                v.push(None);
            } else {
                v.push(Some(serde_json::from_value::<AccessList>(e.clone()).map_err(|e| e.to_string())?));
            }
        }
        access_lists = Some(v);
    }
    Ok(StTransaction {
        gas_price: match field(o, "gasPrice") {
            None => None,
            Some(v) => Some(hex_or_dec256(v, "math.HexOrDecimal256")?),
        },
        nonce: match field(o, "nonce") {
            None => 0,
            Some(v) => hex_or_dec64(v, "math.HexOrDecimal64")?,
        },
        to: match field(o, "to") {
            None => String::new(),
            Some(v) => str_of(v, "string")?.to_string(),
        },
        data: arr("data")?.into_iter().map(|v| str_of(v, "string").map(String::from)).collect::<Result<_, _>>()?,
        access_lists,
        gas_limit: arr("gasLimit")?.into_iter().map(|v| hex_or_dec64(v, "math.HexOrDecimal64")).collect::<Result<_, _>>()?,
        value: arr("value")?.into_iter().map(|v| str_of(v, "string").map(String::from)).collect::<Result<_, _>>()?,
        private_key: match field(o, "secretKey") {
            None => Vec::new(),
            Some(v) => hex_bytes(v, "hexutil.Bytes")?,
        },
    })
}

fn post_from(v: &Value) -> Result<BTreeMap<String, Vec<StPostState>>, String> {
    let o = v.as_object().ok_or("json: cannot unmarshal non-object into post")?;
    let mut out = BTreeMap::new();
    for (fork, list) in o {
        let list = list.as_array().ok_or("json: cannot unmarshal non-array into []tests.stPostState")?;
        let mut ps = Vec::new();
        for e in list {
            let eo = e.as_object().ok_or("json: cannot unmarshal non-object into tests.stPostState")?;
            let h = |name: &str| -> Result<Hash, String> {
                match field(eo, name) {
                    None => Ok(Hash::ZERO),
                    Some(v) => Ok(UnprefixedHash::unmarshal_text(str_of(v, "common.UnprefixedHash")?.as_bytes()).map_err(|e| e.to_string())?.0),
                }
            };
            let idx = |name: &str| -> usize {
                field(eo, "indexes")
                    .and_then(|i| i.as_object())
                    .and_then(|i| field(i, name))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0) as usize
            };
            ps.push(StPostState { root: h("hash")?, logs: h("logs")?, data: idx("data"), gas: idx("gas"), value: idx("value") });
        }
        out.insert(fork.clone(), ps);
    }
    Ok(out)
}

impl StateTest {
    /// Go `(*StateTest).UnmarshalJSON`.
    pub fn from_value(v: &Value) -> Result<StateTest, String> {
        let o = v.as_object().ok_or("json: cannot unmarshal non-object into tests.StateTest")?;
        let env = match field(o, "env") {
            Some(e) => env_from(e)?,
            None => return Err("missing required field 'env'".into()),
        };
        let pre = match field(o, "pre") {
            Some(p) => alloc_from_value(p)?,
            None => GenesisAlloc::new(),
        };
        let tx = match field(o, "transaction") {
            Some(t) => tx_from(t)?,
            None => return Err("missing required field 'transaction'".into()),
        };
        let post = match field(o, "post") {
            Some(p) => post_from(p)?,
            None => BTreeMap::new(),
        };
        Ok(StateTest { json: StJson { env, pre, tx, post } })
    }

    pub fn env(&self) -> &StEnv {
        &self.json.env
    }

    /// Subtests returns all valid subtests of the test (sorted by fork, index).
    pub fn subtests(&self) -> Vec<StateSubtest> {
        let mut sub = Vec::new();
        for (fork, pss) in &self.json.post {
            for i in 0..pss.len() {
                sub.push(StateSubtest { fork: fork.clone(), index: i });
            }
        }
        sub
    }

    pub fn gas_limit(&self, subtest: &StateSubtest) -> u64 {
        let ps = &self.json.post[&subtest.fork][subtest.index];
        self.json.tx.gas_limit[ps.gas]
    }

    /// Run executes a specific subtest and verifies the post-state and logs.
    pub fn run(&self, subtest: &StateSubtest, vmconfig: VmConfig) -> Result<Rc<StateDb>, (Option<Rc<StateDb>>, String)> {
        self.run_snap(subtest, vmconfig, false).map(|(_, s)| s).map_err(|(_, s, e)| (s, e))
    }

    /// Run with the snapshot tree (`snapshotter`), returning it with the state.
    #[allow(clippy::type_complexity)]
    pub fn run_snap(&self, subtest: &StateSubtest, vmconfig: VmConfig, snapshotter: bool) -> Result<(Option<Arc<Tree>>, Rc<StateDb>), (Option<Arc<Tree>>, Option<Rc<StateDb>>, String)> {
        let (snaps, statedb, root) = self.run_no_verify_snap(subtest, vmconfig, snapshotter).map_err(|e| (None, None, e))?;
        let post = &self.json.post[&subtest.fork][subtest.index];
        // N.B: We need to do this in a two-step process, because the first Commit takes care
        // of suicides, and we need to touch the coinbase _after_ it has potentially suicided.
        if root != post.root {
            return Err((
                snaps,
                Some(statedb),
                format!("post state root mismatch: got {}, want {}", hex::encode(root.as_bytes()), hex::encode(post.root.as_bytes())),
            ));
        }
        let logs = rlp_hash_logs(&statedb.logs());
        if logs != post.logs {
            return Err((
                snaps,
                Some(statedb),
                format!("post state logs hash mismatch: got {}, want {}", hex::encode(logs.as_bytes()), hex::encode(post.logs.as_bytes())),
            ));
        }
        Ok((snaps, statedb))
    }

    /// RunNoVerify runs a specific subtest and returns the statedb and post-state root.
    pub fn run_no_verify(&self, subtest: &StateSubtest, vmconfig: VmConfig) -> Result<(Rc<StateDb>, Hash), String> {
        self.run_no_verify_snap(subtest, vmconfig, false).map(|(_, s, r)| (s, r))
    }

    /// RunNoVerify with the snapshot tree of `MakePreState(.., snapshotter)`.
    pub fn run_no_verify_snap(&self, subtest: &StateSubtest, vmconfig: VmConfig, snapshotter: bool) -> Result<(Option<Arc<Tree>>, Rc<StateDb>, Hash), String> {
        let (config, eips) = get_chain_config(&subtest.fork).map_err(|e| e.to_string())?;
        let mut vmconfig = vmconfig;
        vmconfig.extra_eips = eips;
        let header = self.genesis_header();
        let (snaps, statedb) = make_pre_state_snap(&self.json.pre, snapshotter);

        let post = &self.json.post[&subtest.fork][subtest.index];
        let msg = self.json.tx.to_message(post)?;

        // Prepare the EVM.
        let tx_context = new_evm_tx_context(&msg);
        let mut context = new_evm_block_context(&header, None, Some(&self.json.env.coinbase));
        context.get_hash = Arc::new(vm_test_block_hash);
        let config = Arc::new(config);
        let handle: StateHandle = statedb.clone();
        let mut evm = Evm::new(context, tx_context, handle.clone(), handle, config.clone(), vmconfig);

        // Execute the message.
        let snapshot = statedb.snapshot();
        let mut gaspool = GasPool::default();
        gaspool.add_gas(header.gas_limit);
        if apply_message(&mut evm, &msg, &mut gaspool).is_err() {
            statedb.revert_to_snapshot(snapshot);
        }
        drop(evm);

        // Commit block
        let eip158 = config.is_eip158(&header.number);
        let _ = statedb.commit(eip158);
        // Add 0-value mining reward. This only makes a difference in the cases where
        // - the coinbase suicided, or
        // - there are only 'bad' transactions, which aren't executed. In those cases,
        //   the coinbase gets no txfee, so isn't created, and thus needs to be touched
        statedb.add_balance(&header.coinbase, &U256::ZERO);
        // And _now_ get the state root
        let root = statedb.intermediate_root(eip158);
        Ok((snaps, statedb, root))
    }

    /// The header `t.genesis(config).ToBlock(nil)` would produce (only the fields the EVM
    /// context reads; the pre-state root is not needed for execution).
    fn genesis_header(&self) -> Header {
        let env = &self.json.env;
        Header {
            number: U256::from(env.number),
            time: env.timestamp,
            gas_limit: if env.gas_limit == 0 { GENESIS_GAS_LIMIT } else { env.gas_limit },
            difficulty: env.difficulty,
            coinbase: env.coinbase,
            ..Default::default()
        }
    }
}

/// `rlpHash(statedb.Logs())`.
pub fn rlp_hash_logs(logs: &[quorum_types::Log]) -> Hash {
    let mut buf = Vec::new();
    encode_list(&mut buf, |o| logs.iter().for_each(|l| l.rlp_append(o)));
    keccak256(&buf)
}

/// `vmTestBlockHash`
pub fn vm_test_block_hash(n: u64) -> Hash {
    keccak256((n as i64).to_string().as_bytes())
}

/// GetChainConfig takes a fork definition and returns a chain config. The fork definition can be
/// - a plain forkname, e.g. `Byzantium`,
/// - a fork basename, and a list of EIPs to enable; e.g. `Byzantium+1884+1283`.
pub fn get_chain_config(fork_string: &str) -> Result<(ChainConfig, Vec<i32>), String> {
    let mut parts = fork_string.split('+');
    let base_name = parts.next().unwrap_or("");
    let base = forks(base_name).ok_or_else(|| UnsupportedForkError { name: base_name.to_string() }.to_string())?;
    let mut eips = Vec::new();
    for eip in parts {
        match eip.parse::<i64>() {
            Err(_) => return Err("syntax error, invalid eip number 0".to_string()),
            Ok(n) => {
                if n < i32::MIN as i64 || n > i32::MAX as i64 || !quorum_vm::eips::valid_eip(n as i32) {
                    return Err(format!("syntax error, invalid eip number {n}"));
                }
                eips.push(n as i32);
            }
        }
    }
    Ok((base, eips))
}

/// MakePreState commits the pre-state accounts into a fresh in-memory database and re-opens
/// it to start with a clean state.
pub fn make_pre_state(accounts: &GenesisAlloc) -> Rc<StateDb> {
    make_pre_state_snap(accounts, false).1
}

/// `MakePreState(db, accounts, snapshotter)`: with `snapshotter` the state is opened with a
/// snapshot tree generated from the committed pre-state.
pub fn make_pre_state_snap(accounts: &GenesisAlloc, snapshotter: bool) -> (Option<Arc<Tree>>, Rc<StateDb>) {
    let db = rawdb::new_memory_database();
    let sdb = StateDatabase::new(db.clone());
    let statedb = StateDb::new(Hash::ZERO, sdb.clone()).expect("empty state");
    for (addr, a) in accounts {
        statedb.set_code(addr, a.code.clone());
        statedb.set_nonce(addr, a.nonce);
        statedb.set_balance(addr, &a.balance);
        for (k, v) in &a.storage {
            statedb.set_state(addr, k, v);
        }
    }
    // Commit and re-open to start with a clean state.
    let root = statedb.commit(false).unwrap_or(Hash::ZERO);
    let snaps = if snapshotter {
        Tree::new(Arc::new(quorum_state::snapshot::KvAdapter(db)), sdb.trie_db().clone(), 1, root, false, true, false).ok().map(Arc::new)
    } else {
        None
    };
    (snaps.clone(), Rc::new(StateDb::new_with_snaps(root, sdb, snaps).expect("reopen state")))
}

impl StTransaction {
    fn to_message(&self, ps: &StPostState) -> Result<Message, String> {
        // Derive sender from private key if present.
        let mut from = Address::ZERO;
        if !self.private_key.is_empty() {
            let key = quorum_crypto::to_ecdsa(&self.private_key).map_err(|e| format!("invalid private key: {e}"))?;
            from = quorum_crypto::pubkey_to_address(&key.public_key());
        }
        // Parse recipient if present.
        let mut to = None;
        if !self.to.is_empty() {
            to = Some(Address::unmarshal_text(self.to.as_bytes()).map_err(|e| format!("invalid to address: {e}"))?);
        }

        // Get values specific to this post state.
        if ps.data > self.data.len() {
            return Err(format!("tx data index {} out of bounds", ps.data));
        }
        if ps.value > self.value.len() {
            return Err(format!("tx value index {} out of bounds", ps.value));
        }
        if ps.gas > self.gas_limit.len() {
            return Err(format!("tx gas limit index {} out of bounds", ps.gas));
        }
        let data_hex = self.data.get(ps.data).ok_or_else(|| format!("tx data index {} out of bounds", ps.data))?;
        let value_hex = self.value.get(ps.value).ok_or_else(|| format!("tx value index {} out of bounds", ps.value))?;
        let gas_limit = *self.gas_limit.get(ps.gas).ok_or_else(|| format!("tx gas limit index {} out of bounds", ps.gas))?;
        // Value, Data hex encoding is messy: https://github.com/ethereum/tests/issues/203
        let mut value = U256::ZERO;
        if value_hex != "0x" {
            let v = parse_big256(value_hex).ok_or_else(|| format!("invalid tx value {}", quorum_common::math::go_quote(value_hex)))?;
            value = bigint_to_u256(&v).ok_or_else(|| format!("invalid tx value {}", quorum_common::math::go_quote(value_hex)))?;
        }
        let data = hex::decode(data_hex.strip_prefix("0x").unwrap_or(data_hex))
            .map_err(|_| format!("invalid tx data {}", quorum_common::math::go_quote(data_hex)))?;
        let mut access_list = AccessList::default();
        if let Some(als) = &self.access_lists {
            if let Some(Some(al)) = als.get(ps.data) {
                access_list = al.clone();
            }
        }
        Ok(Message::new(from, to, self.nonce, value, gas_limit, self.gas_price.unwrap_or_default(), data, access_list, true))
    }
}
