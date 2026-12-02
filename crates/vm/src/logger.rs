//! Port of `core/vm/logger.go`, `logger_json.go` and `gen_structlog.go`.

use crate::errors::VmError;
use crate::evm::Evm;
use crate::interpreter::ScopeContext;
use crate::opcodes::OpCode;
use quorum_common::{Address, Hash, U256};
use crate::ext::Log;
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A tracer shared between the vm `Config` and its owner (who reads results after execution).
pub type SharedTracer = Arc<Mutex<dyn Tracer + Send>>;

/// Tracer is used to collect execution traces from an EVM transaction
/// execution. CaptureState is called for each step of the VM with the
/// current VM state.
/// Note that reference types are actual VM data structures; make copies
/// if you need to retain them beyond the current call.
pub trait Tracer {
    fn capture_start(&mut self, env: &Evm, from: &Address, to: &Address, create: bool, input: &[u8], gas: u64, value: &U256);
    #[allow(clippy::too_many_arguments)]
    fn capture_state(
        &mut self,
        env: &Evm,
        pc: u64,
        op: OpCode,
        gas: u64,
        cost: u64,
        scope: &ScopeContext<'_>,
        r_data: &[u8],
        depth: i32,
        err: Option<&VmError>,
    );
    #[allow(clippy::too_many_arguments)]
    fn capture_fault(
        &mut self,
        env: &Evm,
        pc: u64,
        op: OpCode,
        gas: u64,
        cost: u64,
        scope: &ScopeContext<'_>,
        depth: i32,
        err: &VmError,
    );
    fn capture_end(&mut self, output: &[u8], gas_used: u64, t: Duration, err: Option<&VmError>);
}

/// Storage represents a contract's storage.
pub type Storage = HashMap<Hash, Hash>;

/// LogConfig are the configuration options for structured logger the EVM
#[derive(Clone, Debug, Default)]
pub struct LogConfig {
    pub disable_memory: bool,      // disable memory capture
    pub disable_stack: bool,       // disable stack capture
    pub disable_storage: bool,     // disable storage capture
    pub disable_return_data: bool, // disable return data capture
    pub debug: bool,               // print output during capture end
    pub limit: usize,              // maximum length of output, but zero means unlimited
}

/// StructLog is emitted to the EVM each cycle and lists information about the current internal state
/// prior to the execution of the statement.
#[derive(Clone, Debug)]
pub struct StructLog {
    pub pc: u64,
    pub op: OpCode,
    pub gas: u64,
    pub gas_cost: u64,
    pub memory: Vec<u8>,
    pub memory_size: usize,
    /// `None` is Go's nil slice (JSON `null`).
    pub stack: Option<Vec<U256>>,
    pub return_data: Vec<u8>,
    pub storage: Option<Storage>,
    pub depth: i32,
    pub refund_counter: u64,
    pub err: Option<VmError>,
}

impl StructLog {
    /// OpName formats the operand name in a human-readable format.
    pub fn op_name(&self) -> String {
        self.op.to_string()
    }

    /// ErrorString formats the log's error as a string.
    pub fn error_string(&self) -> String {
        match &self.err {
            Some(e) => e.to_string(),
            None => String::new(),
        }
    }

    /// The JSON encoding of `StructLog.MarshalJSON` (gen_structlog.go).
    pub fn marshal_json(&self) -> String {
        encode_struct_log(
            self.pc,
            self.op,
            self.gas,
            self.gas_cost,
            &self.memory,
            self.memory_size,
            self.stack.as_deref(),
            &self.return_data,
            self.depth,
            self.refund_counter,
            self.err.as_ref(),
        )
    }
}

/// Go `fmt.Sprintf("%#x", big)` for a non-negative integer.
pub fn hex_u256(v: &U256) -> String {
    format!("0x{:x}", v)
}

/// Escapes a string like Go's `encoding/json` (with HTML escaping, the Encoder default).
pub fn json_string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

#[allow(clippy::too_many_arguments)]
fn encode_struct_log(
    pc: u64,
    op: OpCode,
    gas: u64,
    gas_cost: u64,
    memory: &[u8],
    mem_size: usize,
    stack: Option<&[U256]>,
    return_data: &[u8],
    depth: i32,
    refund: u64,
    err: Option<&VmError>,
) -> String {
    let mut s = String::with_capacity(160 + memory.len() * 2 + return_data.len() * 2);
    let _ = write!(
        s,
        "{{\"pc\":{},\"op\":{},\"gas\":\"0x{:x}\",\"gasCost\":\"0x{:x}\",\"memory\":\"0x{}\",\"memSize\":{},\"stack\":",
        pc,
        op.0,
        gas,
        gas_cost,
        hex::encode(memory),
        mem_size
    );
    match stack {
        None => s.push_str("null"),
        Some(st) => {
            s.push('[');
            for (i, v) in st.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                let _ = write!(s, "\"0x{:x}\"", v);
            }
            s.push(']');
        }
    }
    let _ = write!(
        s,
        ",\"returnStack\":null,\"returnData\":\"0x{}\",\"depth\":{},\"refund\":{},\"opName\":",
        hex::encode(return_data),
        depth,
        refund
    );
    json_string(&op.to_string(), &mut s);
    s.push_str(",\"error\":");
    match err {
        Some(e) => json_string(&e.to_string(), &mut s),
        None => s.push_str("\"\""),
    }
    s.push('}');
    s
}

/// StructLogger is an EVM state logger and implements Tracer.
///
/// StructLogger can capture state based on the given Log configuration and also keeps
/// a track record of modified storage which is used in reporting snapshots of the
/// contract their storage.
pub struct StructLogger {
    cfg: LogConfig,

    storage: HashMap<Address, Storage>,
    logs: Vec<StructLog>,
    output: Vec<u8>,
    err: Option<VmError>,
}

impl StructLogger {
    /// NewStructLogger returns a new logger
    pub fn new(cfg: Option<&LogConfig>) -> StructLogger {
        StructLogger {
            cfg: cfg.cloned().unwrap_or_default(),
            storage: HashMap::new(),
            logs: Vec::new(),
            output: Vec::new(),
            err: None,
        }
    }

    /// StructLogs returns the captured log entries.
    pub fn struct_logs(&self) -> &[StructLog] {
        &self.logs
    }

    /// The storage the logger tracked for `addr` (the `logger.storage[addr]` map of Go).
    pub fn storage_of(&self, addr: &Address) -> Option<&Storage> {
        self.storage.get(addr)
    }

    /// Error returns the VM error captured by the trace.
    pub fn error(&self) -> Option<&VmError> {
        self.err.as_ref()
    }

    /// Output returns the VM return value captured by the trace.
    pub fn output(&self) -> &[u8] {
        &self.output
    }
}

impl Tracer for StructLogger {
    fn capture_start(&mut self, _env: &Evm, _from: &Address, _to: &Address, _create: bool, _input: &[u8], _gas: u64, _value: &U256) {}

    /// CaptureState logs a new structured log message and pushes it out to the environment
    ///
    /// CaptureState also tracks SLOAD/SSTORE ops to track storage change.
    fn capture_state(
        &mut self,
        env: &Evm,
        pc: u64,
        op: OpCode,
        gas: u64,
        cost: u64,
        scope: &ScopeContext<'_>,
        r_data: &[u8],
        depth: i32,
        err: Option<&VmError>,
    ) {
        let memory = &scope.memory;
        let stack = &scope.stack;
        let contract = &*scope.contract;
        // check if already accumulated the specified number of logs
        if self.cfg.limit != 0 && self.cfg.limit <= self.logs.len() {
            return;
        }
        // Copy a snapshot of the current memory state to a new buffer
        let mem = if !self.cfg.disable_memory { memory.data().to_vec() } else { Vec::new() };
        // Copy a snapshot of the current stack state to a new buffer
        let stck = if !self.cfg.disable_stack { Some(stack.data().to_vec()) } else { None };
        // Copy a snapshot of the current storage to a new container
        let mut storage = None;
        if !self.cfg.disable_storage {
            // initialise new changed values storage container for this contract
            // if not present.
            let cstore = self.storage.entry(contract.address()).or_default();
            // capture SLOAD opcodes and record the read entry in the local storage
            if op == OpCode::SLOAD && stack.len() >= 1 {
                let address = crate::common::to_hash(stack.back(0));
                let value = env.state_db.get_state(&contract.address(), &address);
                cstore.insert(address, value);
            }
            // capture SSTORE opcodes and record the written entry in the local storage.
            if op == OpCode::SSTORE && stack.len() >= 2 {
                let value = crate::common::to_hash(stack.back(1));
                let address = crate::common::to_hash(stack.back(0));
                cstore.insert(address, value);
            }
            storage = Some(cstore.clone());
        }
        let rdata = if !self.cfg.disable_return_data { r_data.to_vec() } else { Vec::new() };
        // create a new snapshot of the EVM.
        self.logs.push(StructLog {
            pc,
            op,
            gas,
            gas_cost: cost,
            memory: mem,
            memory_size: memory.len(),
            stack: stck,
            return_data: rdata,
            storage,
            depth,
            refund_counter: env.state_db.get_refund(),
            err: err.cloned(),
        });
    }

    /// CaptureFault implements the Tracer interface to trace an execution fault
    /// while running an opcode.
    fn capture_fault(&mut self, _env: &Evm, _pc: u64, _op: OpCode, _gas: u64, _cost: u64, _scope: &ScopeContext<'_>, _depth: i32, _err: &VmError) {}

    /// CaptureEnd is called after the call finishes to finalize the tracing.
    fn capture_end(&mut self, output: &[u8], _gas_used: u64, _t: Duration, err: Option<&VmError>) {
        self.output = output.to_vec();
        self.err = err.cloned();
        if self.cfg.debug {
            println!("0x{}", hex::encode(output));
            if let Some(e) = err {
                println!(" error: {}", e);
            }
        }
    }
}

/// Go `hex.Dump`.
pub fn hex_dump(data: &[u8]) -> String {
    let mut out = String::new();
    for (i, chunk) in data.chunks(16).enumerate() {
        let _ = write!(out, "{:08x}  ", i * 16);
        for j in 0..16 {
            if j < chunk.len() {
                let _ = write!(out, "{:02x} ", chunk[j]);
            } else {
                out.push_str("   ");
            }
            if j == 7 {
                out.push(' ');
            }
        }
        out.push_str(" |");
        for &b in chunk {
            out.push(if (32..=126).contains(&b) { b as char } else { '.' });
        }
        out.push_str("|\n");
    }
    out
}

/// WriteTrace writes a formatted trace to the given writer
pub fn write_trace<W: Write>(writer: &mut W, logs: &[StructLog]) -> std::io::Result<()> {
    for log in logs {
        write!(writer, "{:<16}pc={:08} gas={} cost={}", log.op.to_string(), log.pc, log.gas, log.gas_cost)?;
        if let Some(e) = &log.err {
            write!(writer, " ERROR: {}", e)?;
        }
        writeln!(writer)?;

        if let Some(stack) = &log.stack {
            if !stack.is_empty() {
                writeln!(writer, "Stack:")?;
                for i in (0..stack.len()).rev() {
                    writeln!(writer, "{:08}  {}", stack.len() - i - 1, hex::encode(stack[i].to_be_bytes::<32>()))?;
                }
            }
        }
        if !log.memory.is_empty() {
            writeln!(writer, "Memory:")?;
            write!(writer, "{}", hex_dump(&log.memory))?;
        }
        if let Some(storage) = &log.storage {
            if !storage.is_empty() {
                writeln!(writer, "Storage:")?;
                let sorted: BTreeMap<_, _> = storage.iter().collect();
                for (h, item) in sorted {
                    writeln!(writer, "{}: {}", hex::encode(h.0), hex::encode(item.0))?;
                }
            }
        }
        if !log.return_data.is_empty() {
            writeln!(writer, "ReturnData:")?;
            write!(writer, "{}", hex_dump(&log.return_data))?;
        }
        writeln!(writer)?;
    }
    Ok(())
}

/// WriteLogs writes vm logs in a readable format to the given writer
pub fn write_logs<W: Write>(writer: &mut W, logs: &[Log]) -> std::io::Result<()> {
    for log in logs {
        writeln!(
            writer,
            "LOG{}: {} bn={} txi={:x}",
            log.topics.len(),
            hex::encode(log.address.0),
            log.block_number,
            log.tx_index
        )?;
        for (i, topic) in log.topics.iter().enumerate() {
            writeln!(writer, "{:08}  {}", i, hex::encode(topic.0))?;
        }
        write!(writer, "{}", hex_dump(&log.data))?;
        writeln!(writer)?;
    }
    Ok(())
}

/// mdLogger outputs information in a format adapted for human readability, and is also a
/// valid markdown table.
pub struct MdLogger<W: Write> {
    out: W,
    cfg: LogConfig,
}

impl<W: Write> MdLogger<W> {
    /// NewMarkdownLogger creates a logger which outputs information in a format adapted
    /// for human readability, and is also a valid markdown table
    pub fn new(cfg: Option<&LogConfig>, writer: W) -> Self {
        MdLogger { out: writer, cfg: cfg.cloned().unwrap_or_default() }
    }
}

impl<W: Write> Tracer for MdLogger<W> {
    fn capture_start(&mut self, _env: &Evm, from: &Address, to: &Address, create: bool, input: &[u8], gas: u64, value: &U256) {
        if !create {
            let _ = write!(
                self.out,
                "From: `{}`\nTo: `{}`\nData: `0x{}`\nGas: `{}`\nValue `{}` wei\n",
                from,
                to,
                hex::encode(input),
                gas,
                value
            );
        } else {
            let _ = write!(
                self.out,
                "From: `{}`\nCreate at: `{}`\nData: `0x{}`\nGas: `{}`\nValue `{}` wei\n",
                from,
                to,
                hex::encode(input),
                gas,
                value
            );
        }
        let _ = write!(
            self.out,
            "\n|  Pc   |      Op     | Cost |   Stack   |   RStack  |  Refund |\n|-------|-------------|------|-----------|-----------|---------|\n"
        );
    }

    /// CaptureState also tracks SLOAD/SSTORE ops to track storage change.
    fn capture_state(
        &mut self,
        env: &Evm,
        pc: u64,
        op: OpCode,
        _gas: u64,
        cost: u64,
        scope: &ScopeContext<'_>,
        _r_data: &[u8],
        _depth: i32,
        err: Option<&VmError>,
    ) {
        let _ = write!(self.out, "| {:4}  | {:>10}  |  {:3} |", pc, op.to_string(), cost);

        if !self.cfg.disable_stack {
            // format stack
            let a: Vec<String> = scope.stack.data().iter().map(|e| e.to_string()).collect();
            let b = format!("[{}]", a.join(","));
            let _ = write!(self.out, "{:>10} |", b);
        }
        let _ = write!(self.out, "{:>10} |", env.state_db.get_refund());
        let _ = writeln!(self.out);
        if let Some(e) = err {
            let _ = writeln!(self.out, "Error: {}", e);
        }
    }

    fn capture_fault(&mut self, _env: &Evm, pc: u64, op: OpCode, _gas: u64, _cost: u64, _scope: &ScopeContext<'_>, _depth: i32, err: &VmError) {
        let _ = write!(self.out, "\nError: at pc={}, op={}: {}\n", pc, op, err);
    }

    fn capture_end(&mut self, output: &[u8], gas_used: u64, _t: Duration, err: Option<&VmError>) {
        let es = match err {
            Some(e) => e.to_string(),
            None => "<nil>".to_string(),
        };
        let _ = write!(self.out, "\nOutput: `0x{}`\nConsumed gas: `{}`\nError: `{}`\n", hex::encode(output), gas_used, es);
    }
}

/// JSONLogger prints execution steps as JSON objects into the provided stream.
pub struct JsonLogger<W: Write> {
    out: W,
    cfg: LogConfig,
}

impl<W: Write> JsonLogger<W> {
    /// NewJSONLogger creates a new EVM tracer that prints execution steps as JSON objects
    /// into the provided stream.
    pub fn new(cfg: Option<&LogConfig>, writer: W) -> Self {
        JsonLogger { out: writer, cfg: cfg.cloned().unwrap_or_default() }
    }

    pub fn into_inner(self) -> W {
        self.out
    }
}

impl<W: Write> Tracer for JsonLogger<W> {
    fn capture_start(&mut self, _env: &Evm, _from: &Address, _to: &Address, _create: bool, _input: &[u8], _gas: u64, _value: &U256) {}

    fn capture_fault(&mut self, _env: &Evm, _pc: u64, _op: OpCode, _gas: u64, _cost: u64, _scope: &ScopeContext<'_>, _depth: i32, _err: &VmError) {}

    /// CaptureState outputs state information on the logger.
    fn capture_state(
        &mut self,
        env: &Evm,
        pc: u64,
        op: OpCode,
        gas: u64,
        cost: u64,
        scope: &ScopeContext<'_>,
        r_data: &[u8],
        depth: i32,
        err: Option<&VmError>,
    ) {
        let memory = &scope.memory;
        let stack = &scope.stack;
        let mem: &[u8] = if !self.cfg.disable_memory { memory.data() } else { &[] };
        let stck: Option<&[U256]> = if !self.cfg.disable_stack { Some(stack.data()) } else { None };
        let rd: &[u8] = if !self.cfg.disable_return_data { r_data } else { &[] };
        let mut line = encode_struct_log(pc, op, gas, cost, mem, memory.len(), stck, rd, depth, env.state_db.get_refund(), err);
        line.push('\n');
        let _ = self.out.write_all(line.as_bytes());
    }

    /// CaptureEnd is triggered at end of execution.
    fn capture_end(&mut self, output: &[u8], gas_used: u64, t: Duration, err: Option<&VmError>) {
        let encode = |e: Option<&str>| -> String {
            let mut s = format!("{{\"output\":\"{}\",\"gasUsed\":\"0x{:x}\",\"time\":{}", hex::encode(output), gas_used, t.as_nanos());
            if let Some(e) = e {
                if !e.is_empty() {
                    s.push_str(",\"error\":");
                    json_string(e, &mut s);
                }
            }
            s.push_str("}\n");
            s
        };
        if let Some(e) = err {
            let _ = self.out.write_all(encode(Some(&e.to_string())).as_bytes());
        }
        let _ = self.out.write_all(encode(None).as_bytes());
    }
}
