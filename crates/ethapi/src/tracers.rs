//! Port of `eth/tracers/api.go` as far as `debug_traceTransaction` with the structured (opcode)
//! logger: the transaction is re-executed on the state it saw, with the struct logger attached
//! to the EVM, and the logs are formatted like `ethapi.FormatLogs`.
//!
//! Not ported (Gaps): the JavaScript and native tracers (`config.tracer`), `traceBlock*`,
//! `traceChain`, `traceCall`, `standardTrace*` and the tracer timeout (only needed by tracers
//! that can run away).

use crate::backend::{ApiError, Backend};
use crate::eth_api::err;
use quorum_common::Hash;
use quorum_rpc::{BlockNumber, CallContext, Service};
use quorum_vm::logger::{LogConfig, SharedTracer, StructLog, StructLogger};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex};

/// `defaultTraceReexec`: the number of blocks the tracer is willing to go back and reexecute
/// to produce missing historical state.
pub const DEFAULT_TRACE_REEXEC: u64 = 128;

/// `TraceConfig` (the embedded `vm.LogConfig` plus `Tracer`, `Timeout` and `Reexec`).
#[derive(Default)]
pub struct TraceConfig {
    pub log: LogConfig,
    pub tracer: Option<String>,
    pub timeout: Option<String>,
    pub reexec: Option<u64>,
}

impl TraceConfig {
    /// Go `json.Unmarshal` into `TraceConfig`: field names are matched case-insensitively.
    fn from_json(v: &Value) -> Result<Option<TraceConfig>, ApiError> {
        let obj = match v {
            Value::Null => return Ok(None),
            Value::Object(o) => o,
            _ => return Err(err("json: cannot unmarshal into Go value of type tracers.TraceConfig")),
        };
        let mut c = TraceConfig::default();
        for (k, v) in obj {
            let bad = |ty: &str, field: &str| err(format!("json: cannot unmarshal {} into Go struct field TraceConfig.{} of type {}", json_kind(v), field, ty));
            match k.to_lowercase().as_str() {
                "disablememory" => c.log.disable_memory = v.as_bool().ok_or_else(|| bad("bool", "DisableMemory"))?,
                "disablestack" => c.log.disable_stack = v.as_bool().ok_or_else(|| bad("bool", "DisableStack"))?,
                "disablestorage" => c.log.disable_storage = v.as_bool().ok_or_else(|| bad("bool", "DisableStorage"))?,
                "disablereturndata" => c.log.disable_return_data = v.as_bool().ok_or_else(|| bad("bool", "DisableReturnData"))?,
                "debug" => c.log.debug = v.as_bool().ok_or_else(|| bad("bool", "Debug"))?,
                "limit" => c.log.limit = v.as_u64().ok_or_else(|| bad("int", "Limit"))? as usize,
                "tracer" if !v.is_null() => c.tracer = Some(v.as_str().ok_or_else(|| bad("string", "Tracer"))?.to_string()),
                "timeout" if !v.is_null() => c.timeout = Some(v.as_str().ok_or_else(|| bad("string", "Timeout"))?.to_string()),
                "reexec" if !v.is_null() => c.reexec = Some(v.as_u64().ok_or_else(|| bad("uint64", "Reexec"))?),
                _ => {}
            }
        }
        Ok(Some(c))
    }
}

fn json_kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// `API` is the collection of tracing APIs exposed over the private debugging endpoint.
#[derive(Clone)]
pub struct TracerApi {
    b: Arc<dyn Backend>,
}

impl TracerApi {
    pub fn new(b: Arc<dyn Backend>) -> TracerApi {
        TracerApi { b }
    }

    /// `TraceTransaction` returns the structured logs created during the execution of EVM
    /// and returns them as a JSON object.
    pub fn trace_transaction(&self, ctx: &CallContext, hash: Hash, config: Option<Value>) -> Result<Value, ApiError> {
        let (tx, block_hash, block_number, index) = match self.b.get_transaction(ctx, &hash)? {
            Some(t) => t,
            None => return Err(err(format!("transaction {} not found", hash.hex()))),
        };
        // It shouldn't happen in practice.
        if block_number == 0 {
            return Err(err("genesis is not traceable"));
        }
        let config = match &config {
            Some(v) => TraceConfig::from_json(v)?,
            None => None,
        };
        let reexec = config.as_ref().and_then(|c| c.reexec).unwrap_or(DEFAULT_TRACE_REEXEC);
        let block = self.block_by_number_and_hash(ctx, block_number, &block_hash)?;
        if let Some(name) = config.as_ref().and_then(|c| c.tracer.as_ref()) {
            return Err(err(format!("tracer {:?} is not supported: only the structured logger is available", name)));
        }
        let log_config = config.as_ref().map(|c| c.log.clone());
        let logger = Arc::new(Mutex::new(StructLogger::new(log_config.as_ref())));
        let tracer: SharedTracer = logger.clone();
        let result = self.b.trace_tx(ctx, &block, index as usize, &tx, reexec, tracer)?;

        // If the result contains a revert reason, return it.
        let mut return_val = hex::encode(result.return_());
        if let Some(r) = result.revert() {
            if !r.is_empty() {
                return_val = hex::encode(r);
            }
        }
        let logger = logger.lock().unwrap();
        Ok(json!({
            "gas": result.used_gas,
            "failed": result.failed(),
            "returnValue": return_val,
            "structLogs": format_logs(logger.struct_logs(), log_config.as_ref()),
        }))
    }

    fn block_by_number_and_hash(&self, ctx: &CallContext, number: u64, hash: &Hash) -> Result<Arc<quorum_types::Block>, ApiError> {
        let block = self.b.block_by_number(ctx, BlockNumber(number as i64))?.ok_or_else(|| err(format!("block #{} not found", number)))?;
        if block.hash() == *hash {
            return Ok(block);
        }
        self.b.block_by_hash(ctx, hash)?.ok_or_else(|| err(format!("block {} not found", hash.hex())))
    }

    pub fn service(self) -> Service {
        Service::named("*tracers.API").method_ctx("traceTransaction", move |c: CallContext, h: Hash, cfg: Option<Value>| self.trace_transaction(&c, h, cfg))
    }
}

/// `ethapi.FormatLogs`: formats the EVM's structured logs for the JSON output. A nil stack,
/// memory or storage is omitted; an empty one is an empty list or object.
pub fn format_logs(logs: &[StructLog], cfg: Option<&LogConfig>) -> Vec<Value> {
    let memory_enabled = !cfg.map(|c| c.disable_memory).unwrap_or(false);
    logs.iter()
        .map(|t| {
            let mut m = Map::new();
            m.insert("pc".into(), json!(t.pc));
            m.insert("op".into(), json!(t.op.to_string()));
            m.insert("gas".into(), json!(t.gas));
            m.insert("gasCost".into(), json!(t.gas_cost));
            m.insert("depth".into(), json!(t.depth));
            if t.err.is_some() {
                // Go: an `error` value that is an `*errors.errorString` marshals as `{}`
                m.insert("error".into(), json!({}));
            }
            if let Some(stack) = &t.stack {
                m.insert("stack".into(), Value::Array(stack.iter().map(|v| json!(format!("{:064x}", v))).collect()));
            }
            if memory_enabled {
                let mem: Vec<Value> = t.memory.chunks_exact(32).map(|c| json!(hex::encode(c))).collect();
                m.insert("memory".into(), Value::Array(mem));
            }
            if let Some(storage) = &t.storage {
                let s: Map<String, Value> = storage.iter().map(|(k, v)| (hex::encode(k.0), json!(hex::encode(v.0)))).collect();
                m.insert("storage".into(), Value::Object(s));
            }
            Value::Object(m)
        })
        .collect()
}
