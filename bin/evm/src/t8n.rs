//! `cmd/evm/internal/t8ntool`: the `transition` (`t8n`) command.

use crate::cli::{flag, FlagDef, Flags, Kind};
use crate::{go_io_err, AppError, Ctx};
use quorum_common::math::num_bigint::BigInt;
use quorum_common::{Address, Hash, U256};
use quorum_core::evm::{can_transfer, transfer};
use quorum_core::gaspool::GasPool;
use quorum_core::genesis::{alloc_from_value, GenesisAccount, GenesisAlloc};
use quorum_core::gojson;
use quorum_core::stack_hasher::StackTrieHasher;
use quorum_core::state_transition::apply_message;
use quorum_core::evm::new_evm_tx_context;
use quorum_state::{go_json_indent_with, DumpAccount, DumpCollector, StateDb};
use quorum_tests::{get_chain_config, json_field, json_hex_or_dec256, json_hex_or_dec64, json_str_of, make_pre_state, rlp_hash_logs};
use quorum_types::{create_bloom, derive_sha, make_signer, sign_tx, Bloom, Receipt, Signer, Transaction};
use quorum_vm::evm::{BlockContext, Evm, StateHandle};
use quorum_vm::logger::{JsonLogger, LogConfig, SharedTracer};
use serde::ser::{SerializeMap, Serializer};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::Write;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

const ERROR_EVM: i32 = 2;
const ERROR_VM_CONFIG: i32 = 3;
const ERROR_MISSING_BLOCKHASH: i32 = 4;
const ERROR_JSON: i32 = 10;
const ERROR_IO: i32 = 11;

pub const FLAGS: &[FlagDef] = &[
    flag("trace", Kind::Bool),
    flag("trace.nomemory", Kind::Bool),
    flag("trace.nostack", Kind::Bool),
    flag("trace.noreturndata", Kind::Bool),
    flag("output.basedir", Kind::Str),
    flag("output.alloc", Kind::Str),
    flag("output.result", Kind::Str),
    flag("output.body", Kind::Str),
    flag("input.alloc", Kind::Str),
    flag("input.env", Kind::Str),
    flag("input.txs", Kind::Str),
    flag("state.fork", Kind::Str),
    flag("state.chainid", Kind::Int64),
    flag("state.reward", Kind::Int64),
    flag("verbosity", Kind::Int),
];

fn numbered(code: i32, msg: String) -> AppError {
    AppError::numbered(code, msg)
}

// ------------------------------------------------------------------------------ logging

/// A minimal `log.Info` with Go's terminal format (UTC timestamps), written to stderr.
fn log_info(verbosity: i64, msg: &str, kvs: &[(&str, String)]) {
    if verbosity < 3 {
        return;
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let secs = now.as_secs() as i64;
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // civil from days (Howard Hinnant)
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let _ = era;
    let mut line = format!(
        "INFO [{:02}-{:02}|{:02}:{:02}:{:02}.{:03}] {:<40}",
        m,
        d,
        rem / 3600,
        rem % 3600 / 60,
        rem % 60,
        now.subsec_millis(),
        msg
    );
    for (k, v) in kvs {
        let needs_quote = v.is_empty() || v.chars().any(|c| c == ' ' || c == '=' || c == '"' || c.is_control());
        if needs_quote {
            line.push_str(&format!(" {}={}", k, quorum_common::math::go_quote(v)));
        } else {
            line.push_str(&format!(" {k}={v}"));
        }
    }
    eprintln!("{line}");
}

// ------------------------------------------------------------------------------ inputs

#[derive(Clone, Debug)]
struct Ommer {
    delta: u64,
    address: Address,
}

#[derive(Clone, Debug)]
struct StEnv {
    coinbase: Address,
    difficulty: U256,
    gas_limit: u64,
    number: u64,
    timestamp: u64,
    block_hashes: Option<BTreeMap<u64, Hash>>,
    ommers: Option<Vec<Ommer>>,
}

fn required<'a>(o: &'a serde_json::Map<String, Value>, name: &str) -> Result<&'a Value, String> {
    json_field(o, name).ok_or_else(|| format!("missing required field '{name}' for stEnv"))
}

fn hash_from_json(v: &Value) -> Result<Hash, String> {
    let s = v.as_str().ok_or_else(|| format!("json: cannot unmarshal {} into Go value of type common.Hash", kind(v)))?;
    Hash::unmarshal_text(s.as_bytes()).map_err(|e| format!("json: cannot unmarshal {e} into Go value of type common.Hash"))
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

/// gencodec `stEnv.UnmarshalJSON`
fn env_from(v: &Value) -> Result<StEnv, String> {
    let o = v.as_object().ok_or_else(|| format!("json: cannot unmarshal {} into Go value of type t8ntool.stEnv", kind(v)))?;
    let cb = json_str_of(required(o, "currentCoinbase")?, "common.UnprefixedAddress")?;
    let coinbase = quorum_common::UnprefixedAddress::unmarshal_text(cb.as_bytes()).map_err(|e| e.to_string())?.0;
    let difficulty = json_hex_or_dec256(required(o, "currentDifficulty")?, "math.HexOrDecimal256")?;
    let gas_limit = json_hex_or_dec64(required(o, "currentGasLimit")?, "math.HexOrDecimal64")?;
    let number = json_hex_or_dec64(required(o, "currentNumber")?, "math.HexOrDecimal64")?;
    let timestamp = json_hex_or_dec64(required(o, "currentTimestamp")?, "math.HexOrDecimal64")?;
    let block_hashes = match json_field(o, "blockHashes") {
        None => None,
        Some(Value::Object(m)) => {
            let mut out = BTreeMap::new();
            for (k, v) in m {
                let n = quorum_common::math::HexOrDecimal64::unmarshal_text(k).map_err(|e| e.to_string())?.0;
                out.insert(n, hash_from_json(v)?);
            }
            Some(out)
        }
        Some(other) => return Err(format!("json: cannot unmarshal {} into Go struct field .blockHashes of type map[math.HexOrDecimal64]common.Hash", kind(other))),
    };
    let ommers = match json_field(o, "ommers") {
        None => None,
        Some(Value::Array(a)) => {
            let mut out = Vec::new();
            for e in a {
                let eo = e.as_object().ok_or("json: cannot unmarshal into ommer")?;
                let delta = json_field(eo, "delta").and_then(|d| d.as_u64()).unwrap_or(0);
                let address = match json_field(eo, "address") {
                    Some(a) => {
                        let s = json_str_of(a, "common.Address")?;
                        Address::unmarshal_text(s.as_bytes()).map_err(|e| format!("json: cannot unmarshal {e} into Go struct field ommer.address of type common.Address"))?
                    }
                    None => Address::ZERO,
                };
                out.push(Ommer { delta, address });
            }
            Some(out)
        }
        Some(other) => return Err(format!("json: cannot unmarshal {} into Go struct field .ommers of type []t8ntool.ommer", kind(other))),
    };
    Ok(StEnv { coinbase, difficulty, gas_limit, number, timestamp, block_hashes, ommers })
}

struct TxWithKey {
    key: Option<quorum_crypto::PrivateKey>,
    tx: Transaction,
}

fn tx_with_key_from(v: &Value) -> Result<TxWithKey, String> {
    let o = v.as_object().ok_or_else(|| format!("json: cannot unmarshal {} into Go value of type t8ntool.txWithKey", kind(v)))?;
    let mut key = None;
    if let Some(k) = json_field(o, "secretKey") {
        let s = k.as_str().ok_or_else(|| format!("json: cannot unmarshal {} into Go struct field sKey.secretKey of type common.Hash", kind(k)))?;
        let h = Hash::unmarshal_text(s.as_bytes())
            .map_err(|e| format!("json: cannot unmarshal {e} into Go struct field sKey.secretKey of type common.Hash"))?;
        let hex = hex::encode(h.as_bytes());
        key = Some(quorum_crypto::hex_to_ecdsa(&hex).map_err(|e| e.to_string())?);
    }
    let tx = Transaction::from_json_value(v).map_err(|e| e.to_string())?;
    Ok(TxWithKey { key, tx })
}

// ------------------------------------------------------------------------------ outputs

/// `Alloc` (the `core.GenesisAlloc` the dump is turned into).
struct AllocCollector {
    alloc: GenesisAlloc,
}

impl DumpCollector for AllocCollector {
    fn on_root(&mut self, _root: Hash) {}
    fn on_account(&mut self, addr: Address, a: DumpAccount) {
        let balance = a.balance.parse::<BigInt>().ok().and_then(|b| quorum_common::math::bigint_to_u256(&b)).unwrap_or(U256::ZERO);
        let storage = a.storage.as_ref().map(|st| st.iter().map(|(k, v)| (*k, Hash::from_hex(v))).collect::<BTreeMap<_, _>>());
        self.alloc.insert(
            addr,
            GenesisAccount {
                code: quorum_common::bytes::from_hex(&a.code),
                storage: storage.unwrap_or_default(),
                balance,
                nonce: a.nonce,
                private_key: Vec::new(),
            },
        );
    }
}

/// Go marshals `map[common.Address]core.GenesisAccount` with sorted `0x…` keys.
struct AllocJson<'a>(&'a GenesisAlloc);

impl Serialize for AllocJson<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(Some(self.0.len()))?;
        for (k, v) in self.0 {
            m.serialize_entry(&format!("0x{}", hex::encode(k.0)), v)?;
        }
        m.end()
    }
}

/// `ExecutionResult`
struct ExecutionResult {
    state_root: Hash,
    tx_root: Hash,
    receipt_root: Hash,
    logs_hash: Hash,
    bloom: Bloom,
    receipts: Vec<Receipt>,
    rejected: Vec<usize>,
}

fn hex_hash(h: &Hash) -> String {
    format!("0x{}", hex::encode(h.0))
}

impl Serialize for ExecutionResult {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(None)?;
        m.serialize_entry("stateRoot", &hex_hash(&self.state_root))?;
        m.serialize_entry("txRoot", &hex_hash(&self.tx_root))?;
        m.serialize_entry("receiptRoot", &hex_hash(&self.receipt_root))?;
        m.serialize_entry("logsHash", &hex_hash(&self.logs_hash))?;
        m.serialize_entry("logsBloom", &self.bloom)?;
        m.serialize_entry("receipts", &ReceiptsJson(&self.receipts))?;
        if !self.rejected.is_empty() {
            m.serialize_entry("rejected", &self.rejected)?;
        }
        m.end()
    }
}

/// Go's `types.Receipt` JSON, with `logs: null` when the transaction emitted no logs (Go's
/// `GetLogs` returns a nil slice then; `types::Receipt` cannot tell nil from empty).
struct ReceiptsJson<'a>(&'a [Receipt]);

struct ReceiptJson<'a>(&'a Receipt);

impl Serialize for ReceiptsJson<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        let mut q = s.serialize_seq(Some(self.0.len()))?;
        for r in self.0 {
            q.serialize_element(&ReceiptJson(r))?;
        }
        q.end()
    }
}

impl Serialize for ReceiptJson<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use quorum_common::hexutil;
        let r = self.0;
        let mut m = s.serialize_map(None)?;
        if r.tx_type != 0 {
            m.serialize_entry("type", &hexutil::encode_u64(r.tx_type as u64))?;
        }
        m.serialize_entry("root", &hexutil::encode(&r.post_state))?;
        m.serialize_entry("status", &hexutil::encode_u64(r.status))?;
        m.serialize_entry("cumulativeGasUsed", &hexutil::encode_u64(r.cumulative_gas_used))?;
        m.serialize_entry("logsBloom", &r.bloom)?;
        if r.logs.is_empty() {
            m.serialize_entry("logs", &None::<Vec<u8>>)?;
        } else {
            m.serialize_entry("logs", &r.logs)?;
        }
        m.serialize_entry("transactionHash", &r.tx_hash)?;
        m.serialize_entry("contractAddress", &r.contract_address)?;
        m.serialize_entry("gasUsed", &hexutil::encode_u64(r.gas_used))?;
        m.serialize_entry("blockHash", &r.block_hash)?;
        if let Some(bn) = &r.block_number {
            m.serialize_entry("blockNumber", &hexutil::encode_u256(bn))?;
        }
        m.serialize_entry("transactionIndex", &hexutil::encode_u64(r.transaction_index))?;
        m.end()
    }
}

enum Obj<'a> {
    Alloc(&'a GenesisAlloc),
    Result(&'a ExecutionResult),
    Body(&'a [u8]),
}

impl Serialize for Obj<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Obj::Alloc(a) => AllocJson(a).serialize(s),
            Obj::Result(r) => r.serialize(s),
            Obj::Body(b) => s.serialize_str(&format!("0x{}", hex::encode(b))),
        }
    }
}

struct ObjMap<'a>(Vec<(&'static str, Obj<'a>)>);

impl Serialize for ObjMap<'_> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut v: Vec<&(&'static str, Obj)> = self.0.iter().collect();
        v.sort_by_key(|e| e.0);
        let mut m = s.serialize_map(Some(v.len()))?;
        for (k, o) in v {
            m.serialize_entry(k, o)?;
        }
        m.end()
    }
}

fn join(base: &str, f: &str) -> String {
    // path.Join(baseDir, filename)
    let p = if base.is_empty() { f.to_string() } else { format!("{base}/{f}") };
    let mut parts: Vec<&str> = Vec::new();
    let abs = p.starts_with('/');
    for c in p.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                if matches!(parts.last(), Some(l) if *l != "..") {
                    parts.pop();
                } else if !abs {
                    parts.push("..");
                }
            }
            c => parts.push(c),
        }
    }
    let j = parts.join("/");
    if abs {
        format!("/{j}")
    } else if j.is_empty() {
        ".".to_string()
    } else {
        j
    }
}

/// `saveFile`
fn save_file(verbosity: i64, base_dir: &str, filename: &str, data: &Obj) -> Result<(), AppError> {
    let b = go_json_indent_with(data, b" ");
    let location = join(base_dir, filename);
    std::fs::write(&location, b.as_bytes()).map_err(|e| numbered(ERROR_IO, format!("failed writing output: {}", go_io_err("open", &location, &e))))?;
    log_info(verbosity, "Wrote file", &[("file", location)]);
    Ok(())
}

/// `dispatchOutput`
fn dispatch_output(verbosity: i64, f: &Flags, base_dir: &str, result: &ExecutionResult, alloc: &GenesisAlloc, body: &[u8]) -> Result<(), AppError> {
    let mut stdout_obj: Vec<(&'static str, Obj)> = Vec::new();
    let mut stderr_obj: Vec<(&'static str, Obj)> = Vec::new();
    let items = [
        (f.string("output.alloc", "alloc.json"), "alloc", Obj::Alloc(alloc)),
        (f.string("output.result", "result.json"), "result", Obj::Result(result)),
        (f.string("output.body", ""), "body", Obj::Body(body)),
    ];
    for (f_name, name, obj) in items {
        match f_name.as_str() {
            "stdout" => stdout_obj.push((name, obj)),
            "stderr" => stderr_obj.push((name, obj)),
            "" => {} // don't save
            _ => save_file(verbosity, base_dir, &f_name, &obj)?, // save to file
        }
    }
    if !stdout_obj.is_empty() {
        let b = go_json_indent_with(&ObjMap(stdout_obj), b" ");
        let mut o = std::io::stdout().lock();
        let _ = o.write_all(b.as_bytes());
        let _ = o.flush();
    }
    if !stderr_obj.is_empty() {
        let b = go_json_indent_with(&ObjMap(stderr_obj), b" ");
        let _ = std::io::stderr().write_all(b.as_bytes());
    }
    Ok(())
}

// ------------------------------------------------------------------------------ main

/// Go `os.MkdirAll(path, 0755)` with Go's error text.
fn go_mkdir_all(path: &str) -> Result<(), String> {
    use std::os::unix::fs::DirBuilderExt;
    match std::fs::metadata(path) {
        Ok(m) if m.is_dir() => return Ok(()),
        Ok(_) => return Err(format!("mkdir {path}: not a directory")),
        Err(_) => {}
    }
    // Slow path: make sure parent exists and then call Mkdir for path.
    let trimmed = path.trim_end_matches('/');
    if let Some(i) = trimmed.rfind('/') {
        if i > 0 {
            go_mkdir_all(&trimmed[..i])?;
        }
    }
    match std::fs::DirBuilder::new().mode(0o755).create(path) {
        Ok(()) => Ok(()),
        Err(e) => {
            // Handle arguments like "foo/." by double-checking that directory doesn't exist.
            if std::fs::metadata(path).map(|m| m.is_dir()).unwrap_or(false) {
                return Ok(());
            }
            let reason = match e.raw_os_error() {
                Some(13) => "permission denied",
                Some(17) => "file exists",
                Some(20) => "not a directory",
                Some(30) => "read-only file system",
                Some(2) => "no such file or directory",
                _ => return Err(format!("mkdir {path}: {e}")),
            };
            Err(format!("mkdir {path}: {reason}"))
        }
    }
}

fn read_input(path: &str, what: &str) -> Result<Vec<u8>, AppError> {
    std::fs::read(path).map_err(|e| numbered(ERROR_IO, format!("failed reading {what} file: {}", go_io_err("open", path, &e))))
}

pub fn main(_ctx: &Ctx, f: &Flags) -> Result<(), AppError> {
    let verbosity = f.int64("verbosity", 3);
    let mut base_dir = String::new();
    // If user specified a basedir, make sure it exists
    if f.is_set("output.basedir") {
        let base = f.string("output.basedir", "");
        if !base.is_empty() {
            go_mkdir_all(&base).map_err(|e| numbered(ERROR_IO, format!("failed creating output basedir: {e}")))?;
            base_dir = base;
        }
    }
    let trace = f.bool("trace");
    let log_config = LogConfig {
        disable_stack: f.bool("trace.nostack"),
        disable_memory: f.bool("trace.nomemory"),
        disable_return_data: f.bool("trace.noreturndata"),
        debug: true,
        ..Default::default()
    };
    let get_tracer = |tx_index: usize, tx_hash: &Hash| -> Result<Option<SharedTracer>, AppError> {
        if !trace {
            return Ok(None);
        }
        let name = join(&base_dir, &format!("trace-{}-{}.jsonl", tx_index, hex_hash(tx_hash)));
        let file = std::fs::File::create(&name).map_err(|e| numbered(ERROR_IO, format!("failed creating trace-file: {}", go_io_err("open", &name, &e))))?;
        let t: SharedTracer = Arc::new(Mutex::new(JsonLogger::new(Some(&log_config), file)));
        Ok(Some(t))
    };

    // We need to load three things: alloc, env and transactions. May be either in stdin input
    // or in files. Check if anything needs to be read from stdin
    let alloc_str = f.string("input.alloc", "alloc.json");
    let env_str = f.string("input.env", "env.json");
    let tx_str = f.string("input.txs", "txs.json");
    let mut input_alloc: Option<Value> = None;
    let mut input_env: Option<Value> = None;
    let mut input_txs: Option<Value> = None;
    if alloc_str == "stdin" || env_str == "stdin" || tx_str == "stdin" {
        let mut data = Vec::new();
        let _ = std::io::Read::read_to_end(&mut std::io::stdin(), &mut data);
        if let Ok(Value::Object(o)) = gojson::decode_first(&data) {
            input_alloc = json_field(&o, "alloc").cloned();
            input_env = json_field(&o, "env").cloned();
            input_txs = json_field(&o, "txs").cloned();
        }
    }
    // Figure out the prestate alloc
    let pre: GenesisAlloc = if alloc_str != "stdin" {
        let data = read_input(&alloc_str, "alloc")?;
        let v = gojson::decode_first(&data).map_err(|e| numbered(ERROR_JSON, format!("Failed unmarshaling alloc-file: {e}")))?;
        if !v.is_object() {
            return Err(numbered(
                ERROR_JSON,
                format!("Failed unmarshaling alloc-file: json: cannot unmarshal {} into Go value of type map[common.UnprefixedAddress]core.GenesisAccount", kind(&v)),
            ));
        }
        alloc_from_value(&v).map_err(|e| numbered(ERROR_JSON, format!("Failed unmarshaling alloc-file: {e}")))?
    } else {
        match &input_alloc {
            Some(v) => alloc_from_value(v).unwrap_or_default(),
            None => GenesisAlloc::new(),
        }
    };

    // Set the block environment
    let env: StEnv = if env_str != "stdin" {
        let data = read_input(&env_str, "env")?;
        let v = gojson::decode_first(&data).map_err(|e| numbered(ERROR_JSON, format!("Failed unmarshaling env-file: {e}")))?;
        env_from(&v).map_err(|e| numbered(ERROR_JSON, format!("Failed unmarshaling env-file: {e}")))?
    } else {
        match input_env.as_ref().map(env_from) {
            Some(Ok(e)) => e,
            _ => return Err(AppError { code: 2, msg: "panic: runtime error: invalid memory address or nil pointer dereference".into() }),
        }
    };

    // Construct the chainconfig
    let (mut chain_config, extra_eips) = get_chain_config(&f.string("state.fork", "Istanbul"))
        .map_err(|e| numbered(ERROR_VM_CONFIG, format!("Failed constructing chain configuration: {e}")))?;
    // Set the chain id
    let chain_id = f.int64("state.chainid", 1);
    chain_config.chain_id = Some(if chain_id >= 0 { U256::from(chain_id as u64) } else { U256::ZERO.wrapping_sub(U256::from(chain_id.unsigned_abs())) });

    let txs_with_keys: Vec<TxWithKey> = {
        let v: Value = if tx_str != "stdin" {
            let data = read_input(&tx_str, "txs")?;
            gojson::decode_first(&data).map_err(|e| numbered(ERROR_JSON, format!("Failed unmarshaling txs-file: {e}")))?
        } else {
            input_txs.unwrap_or(Value::Null)
        };
        match v {
            Value::Null => Vec::new(),
            Value::Array(a) => {
                let mut out = Vec::new();
                for e in &a {
                    out.push(tx_with_key_from(e).map_err(|e| numbered(ERROR_JSON, format!("Failed unmarshaling txs-file: {e}")))?);
                }
                out
            }
            other => {
                return Err(numbered(
                    ERROR_JSON,
                    format!("Failed unmarshaling txs-file: json: cannot unmarshal {} into Go value of type []*t8ntool.txWithKey", kind(&other)),
                ))
            }
        }
    };
    // We may have to sign the transactions.
    let signer = make_signer(&chain_config, &U256::from(env.number));
    let txs = sign_unsigned_transactions(txs_with_keys, &*signer)?;

    // Run the test and aggregate the result
    let chain_config = Arc::new(chain_config);
    let (state, result) = apply(verbosity, &env, &pre, chain_config, extra_eips, &txs, f.int64("state.reward", 0), &get_tracer)?;
    let body = {
        let mut buf = Vec::new();
        quorum_rlp::encode_list(&mut buf, |o| txs.iter().for_each(|t| quorum_rlp::Encodable::rlp_append(&**t, o)));
        buf
    };
    // Dump the excution result
    let mut collector = AllocCollector { alloc: GenesisAlloc::new() };
    state.dump_to_collector(&mut collector, false, false, false, &[], usize::MAX);
    dispatch_output(verbosity, f, &base_dir, &result, &collector.alloc, &body)
}

/// `signUnsignedTransactions`
fn sign_unsigned_transactions(txs: Vec<TxWithKey>, signer: &dyn Signer) -> Result<Vec<Arc<Transaction>>, AppError> {
    let mut signed = Vec::new();
    for (i, t) in txs.into_iter().enumerate() {
        let (v, r, s) = t.tx.raw_signature_values();
        if let Some(key) = &t.key {
            if v.bit_len() + r.bit_len() + s.bit_len() == 0 {
                // This transaction needs to be signed
                let st = sign_tx(&t.tx, signer, key).map_err(|e| numbered(ERROR_JSON, format!("Failed signing transactions: ERROR({}): Tx {}: failed to sign tx: {}", ERROR_JSON, i, e)))?;
                signed.push(Arc::new(st));
                continue;
            }
        }
        // Already signed
        signed.push(Arc::new(t.tx));
    }
    Ok(signed)
}

/// `Prestate.Apply`
#[allow(clippy::too_many_arguments)]
fn apply(
    verbosity: i64,
    env: &StEnv,
    pre: &GenesisAlloc,
    chain_config: Arc<quorum_params::ChainConfig>,
    extra_eips: Vec<i32>,
    txs: &[Arc<Transaction>],
    mining_reward: i64,
    get_tracer: &dyn Fn(usize, &Hash) -> Result<Option<SharedTracer>, AppError>,
) -> Result<(Rc<StateDb>, ExecutionResult), AppError> {
    // Capture errors for BLOCKHASH operation, if we haven't been supplied the required
    // blockhashes
    let hash_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let block_hashes = Arc::new(env.block_hashes.clone());
    let get_hash = {
        let he = hash_error.clone();
        let bh = block_hashes.clone();
        Arc::new(move |num: u64| -> Hash {
            match &*bh {
                None => {
                    *he.lock().unwrap() = Some(format!("getHash({num}) invoked, no blockhashes provided"));
                    Hash::ZERO
                }
                Some(m) => match m.get(&num) {
                    Some(h) => *h,
                    None => {
                        *he.lock().unwrap() = Some(format!("getHash({num}) invoked, blockhash for that block not provided"));
                        Hash::ZERO
                    }
                },
            }
        })
    };
    let statedb = make_pre_state(pre);
    let private_statedb = make_pre_state(pre); // Quorum private state db
    let signer = make_signer(&chain_config, &U256::from(env.number));
    let mut gaspool = GasPool::default();
    let block_hash = {
        let mut h = Hash::ZERO;
        h.0[0] = 0x13;
        h.0[1] = 0x37;
        h
    };
    let mut rejected: Vec<usize> = Vec::new();
    let mut included: Vec<Arc<Transaction>> = Vec::new();
    let mut gas_used = 0u64;
    let mut receipts: Vec<Receipt> = Vec::new();
    let mut tx_index = 0usize;
    gaspool.add_gas(env.gas_limit);
    let vm_context = BlockContext {
        can_transfer: Arc::new(|db, a, v| can_transfer(db, a, v)),
        transfer: Arc::new(|db, s, r, v| transfer(db, s, r, v)),
        get_hash,
        coinbase: env.coinbase,
        block_number: U256::from(env.number),
        time: U256::from(env.timestamp),
        difficulty: env.difficulty,
        gas_limit: env.gas_limit,
    };
    let block_number = U256::from(env.number);
    // If DAO is supported/enabled, we need to handle it here. In geth 'proper', it's done in
    // StateProcessor.Process(block, ...), right before transactions are applied.
    if chain_config.dao_fork_support && chain_config.dao_fork_block.as_ref() == Some(&block_number) {
        apply_dao_hard_fork(&statedb);
    }
    let is_byzantium = chain_config.is_byzantium(&block_number);
    let is_eip158 = chain_config.is_eip158(&block_number);

    for (i, tx) in txs.iter().enumerate() {
        let msg = match tx.as_message(&*signer) {
            Ok(m) => m,
            Err(e) => {
                log_info(verbosity, "rejected tx", &[("index", i.to_string()), ("hash", tx.hash().terminal_string()), ("error", e.to_string())]);
                rejected.push(i);
                continue;
            }
        };
        let tracer = get_tracer(tx_index, &tx.hash())?;
        let vm_config = quorum_vm::interpreter::Config { debug: tracer.is_some(), tracer, extra_eips: extra_eips.clone(), ..Default::default() };
        statedb.prepare(tx.hash(), block_hash, tx_index);
        private_statedb.prepare(tx.hash(), block_hash, tx_index);
        let tx_context = new_evm_tx_context(&msg);
        let snapshot = statedb.snapshot();
        let public: StateHandle = statedb.clone();
        let private: StateHandle = private_statedb.clone();
        let mut evm = Evm::new(vm_context.clone(), tx_context, public, private, chain_config.clone(), vm_config);

        // (ret []byte, usedGas uint64, failed bool, err error)
        let msg_result = match apply_message(&mut evm, &msg, &mut gaspool) {
            Ok(r) => r,
            Err(e) => {
                statedb.revert_to_snapshot(snapshot);
                log_info(
                    verbosity,
                    "rejected tx",
                    &[("index", i.to_string()), ("hash", tx.hash().terminal_string()), ("from", msg.from().checksum_hex()), ("error", e.to_string())],
                );
                rejected.push(i);
                continue;
            }
        };
        included.push(tx.clone());
        if let Some(he) = hash_error.lock().unwrap().clone() {
            return Err(numbered(ERROR_MISSING_BLOCKHASH, he));
        }
        gas_used += msg_result.used_gas;

        // Receipt:
        {
            let mut root: Vec<u8> = Vec::new();
            if is_byzantium {
                statedb.finalise(true);
            } else {
                root = statedb.intermediate_root(is_eip158).0.to_vec();
            }

            // Create a new receipt for the transaction, storing the intermediate root and gas
            // used by the tx.
            let mut receipt = Receipt { tx_type: tx.tx_type(), post_state: root, cumulative_gas_used: gas_used, ..Default::default() };
            receipt.status = if msg_result.err.is_some() { 0 } else { 1 };
            receipt.tx_hash = tx.hash();
            receipt.gas_used = msg_result.used_gas;

            // If the transaction created a contract, store the creation address in the receipt.
            if msg.to().is_none() {
                receipt.contract_address = quorum_crypto::create_address(evm.tx_context.origin, tx.nonce());
            }

            // Set the receipt logs and create the bloom filter.
            receipt.logs = statedb.get_logs(&tx.hash());
            receipt.bloom = create_bloom(std::slice::from_ref(&receipt));
            // These three are non-consensus fields:
            receipt.transaction_index = tx_index as u64;
            receipts.push(receipt);
        }

        tx_index += 1;
    }
    statedb.intermediate_root(is_eip158);
    // Add mining reward?
    if mining_reward > 0 {
        // Add mining reward. The mining reward may be `0`, which only makes a difference in the
        // cases where
        // - the coinbase suicided, or
        // - there are only 'bad' transactions, which aren't executed. In those cases, the
        //   coinbase gets no txfee, so isn't created, and thus needs to be touched
        let block_reward = BigInt::from(mining_reward);
        let mut miner_reward = block_reward.clone();
        let per_ommer = &block_reward / BigInt::from(32);
        for ommer in env.ommers.iter().flatten() {
            // Add 1/32th for each ommer included
            miner_reward += &per_ommer;
            // Add (8-delta)/8
            let reward = (BigInt::from(8) - BigInt::from(ommer.delta)) * &block_reward / BigInt::from(8);
            add_balance_big(&statedb, &ommer.address, &reward);
        }
        add_balance_big(&statedb, &env.coinbase, &miner_reward);
    }
    // Commit block
    let root = match statedb.commit(is_eip158) {
        Ok(r) => r,
        Err(e) => {
            eprint!("Could not commit state: {e}");
            return Err(numbered(ERROR_EVM, format!("could not commit state: {e}")));
        }
    };
    let exec = ExecutionResult {
        state_root: root,
        tx_root: derive_sha(&included, &mut StackTrieHasher::new()),
        receipt_root: derive_sha(&receipts, &mut StackTrieHasher::new()),
        bloom: create_bloom(&receipts),
        logs_hash: rlp_hash_logs(&statedb.logs()),
        receipts,
        rejected,
    };
    Ok((statedb, exec))
}

/// `statedb.AddBalance(addr, big)` for a possibly negative amount (Go big.Int arithmetic).
fn add_balance_big(db: &StateDb, addr: &Address, amount: &BigInt) {
    use quorum_common::math::num_bigint::Sign;
    if amount.sign() == Sign::Minus {
        let abs = -amount.clone();
        db.sub_balance(addr, &quorum_common::math::bigint_to_u256(&abs).unwrap_or(U256::ZERO));
    } else {
        db.add_balance(addr, &quorum_common::math::bigint_to_u256(amount).unwrap_or(U256::ZERO));
    }
}

/// `misc.ApplyDAOHardFork`
fn apply_dao_hard_fork(statedb: &StateDb) {
    let refund = quorum_params::dao_refund_contract();
    // Create the DAO refund contract if it's not present yet
    if !statedb.exist(&refund) {
        statedb.create_account(&refund);
    }
    // Move every DAO account and extra-balance account funds into the refund contract
    for addr in quorum_params::dao_drain_list() {
        let bal = statedb.get_balance(&addr);
        statedb.add_balance(&refund, &bal);
        statedb.set_balance(&addr, &U256::ZERO);
    }
}
