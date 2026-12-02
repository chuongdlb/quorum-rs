//! `cmd/evm/runner.go`, `compiler.go`, `disasm.go`.

use crate::{alloc, fatalf, go_io_err, read_file, AppError, Ctx};
use quorum_common::duration::Duration as GoDuration;
use quorum_common::math::num_bigint::{BigInt, Sign};
use quorum_common::math::parse_big256;
use quorum_common::bytes::{from_hex, hex2bytes};
use quorum_common::{Address, Hash, U256};
use quorum_core::asm;
use quorum_core::genesis::Genesis;
use quorum_ethdb::rawdb;
use quorum_state::{StateDatabase, StateDb};
use quorum_vm::logger::{write_logs, write_trace, JsonLogger, LogConfig, SharedTracer, StructLogger};
use quorum_vm::runtime::{self, Config};
use std::io::Write;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// `compileCmd`
pub fn compile_cmd(ctx: &Ctx) -> Result<(), AppError> {
    let debug = ctx.global.bool("debug");
    if ctx.first().is_empty() {
        return Err(AppError::new("filename required"));
    }
    let fnm = ctx.first();
    let src = read_file(fnm).map_err(AppError::new)?;
    let bin = asm::compile(fnm, &src, debug).map_err(AppError::new)?;
    println!("{bin}");
    Ok(())
}

/// `disasmCmd`
pub fn disasm_cmd(ctx: &Ctx) -> Result<(), AppError> {
    let input: String = if !ctx.first().is_empty() {
        String::from_utf8_lossy(&read_file(ctx.first()).map_err(AppError::new)?).into_owned()
    } else if ctx.global.is_set("input") {
        ctx.global.string("input", "")
    } else {
        return Err(AppError::new("Missing filename or --input value"));
    };
    let code = input.trim();
    println!("{code}");
    let _ = std::io::stdout().flush();
    asm::print_disassembled(code).map_err(AppError::new)
}

/// A (possibly negative) `*big.Int` converted like `uint256.Int.SetFromBig` (wrapping).
pub fn big_to_u256_wrapping(v: &BigInt) -> U256 {
    let (sign, mag) = v.to_u64_digits();
    let mut limbs = [0u64; 4];
    for (i, d) in mag.iter().take(4).enumerate() {
        limbs[i] = *d;
    }
    let u = U256::from_limbs(limbs);
    if sign == Sign::Minus {
        U256::ZERO.wrapping_sub(u)
    } else {
        u
    }
}

/// `utils.GlobalBig(ctx, name)` as a U256 (flags are validated at parse time).
fn global_big(ctx: &Ctx, name: &str) -> U256 {
    match ctx.global.raw(name) {
        Some(s) => parse_big256(s).map(|b| big_to_u256_wrapping(&b)).unwrap_or(U256::ZERO),
        None => U256::ZERO,
    }
}

struct ExecStats {
    time: GoDuration,
    allocs: i64,
    bytes_allocated: i64,
}

type ExecOut = (Vec<u8>, u64, Option<String>);

fn timed_exec(bench: bool, exec: &mut dyn FnMut() -> ExecOut) -> (ExecOut, ExecStats) {
    if bench {
        // testing.Benchmark: run b.N iterations, growing N until the run lasts >= 1s.
        let mut last: ExecOut = (Vec::new(), 0, None);
        let mut n = 1u64;
        let (total_ns, allocs, bytes);
        loop {
            let (m0, b0) = alloc::stats();
            let start = Instant::now();
            for _ in 0..n {
                last = exec();
            }
            let el = start.elapsed().as_nanos();
            let (m1, b1) = alloc::stats();
            if el >= 1_000_000_000 || n >= 1_000_000_000 {
                total_ns = el;
                allocs = m1 - m0;
                bytes = b1 - b0;
                break;
            }
            let goal = 1_000_000_000u128;
            let mut next = if el == 0 { 100 * n as u128 } else { goal * n as u128 / el };
            next += next / 5;
            n = next.min(100 * n as u128).max(n as u128 + 1).min(1_000_000_000) as u64;
        }
        let stats = ExecStats { time: GoDuration((total_ns / n as u128) as i64), allocs: (allocs / n) as i64, bytes_allocated: (bytes / n) as i64 };
        (last, stats)
    } else {
        let (m0, b0) = alloc::stats();
        let start = Instant::now();
        let o = exec();
        let el = start.elapsed();
        let (m1, b1) = alloc::stats();
        (o, ExecStats { time: GoDuration(el.as_nanos() as i64), allocs: (m1 - m0) as i64, bytes_allocated: (b1 - b0) as i64 })
    }
}

fn read_genesis(path: &str) -> Genesis {
    if path.is_empty() {
        fatalf("Must supply path to genesis JSON file".to_string());
    }
    let data = match std::fs::read(path) {
        Ok(d) => d,
        Err(e) => fatalf(format!("Failed to read genesis file: {}", go_io_err("open", path, &e))),
    };
    match quorum_core::gojson::decode_first(&data).and_then(|v| quorum_core::genesis::genesis_from_value(&v)) {
        Ok(g) => g,
        Err(e) => fatalf(format!("invalid genesis file: {e}")),
    }
}

/// `common.BytesToAddress([]byte(s))`
fn bytes_to_address(b: &[u8]) -> Address {
    let mut a = [0u8; 20];
    let b = if b.len() > 20 { &b[b.len() - 20..] } else { b };
    a[20 - b.len()..].copy_from_slice(b);
    Address(a)
}

/// `runCmd`
pub fn run_cmd(ctx: &Ctx) -> Result<(), AppError> {
    let g = &ctx.global;
    let statdump = g.bool("statdump");
    let bench = g.bool("bench");
    if statdump || bench {
        alloc::enable();
    }
    let logconfig = LogConfig {
        disable_memory: g.bool("nomemory"),
        disable_stack: g.bool("nostack"),
        disable_storage: g.bool("nostorage"),
        disable_return_data: g.bool("noreturndata"),
        debug: g.bool("debug"),
        ..Default::default()
    };

    let mut sender = bytes_to_address(b"sender");
    let mut receiver = bytes_to_address(b"receiver");
    let mut tracer: Option<SharedTracer> = None;
    let mut debug_logger: Option<Arc<Mutex<StructLogger>>> = None;
    if g.bool("json") {
        tracer = Some(Arc::new(Mutex::new(JsonLogger::new(Some(&logconfig), std::io::stdout()))));
    } else if g.bool("debug") {
        let l = Arc::new(Mutex::new(StructLogger::new(Some(&logconfig))));
        tracer = Some(l.clone());
        debug_logger = Some(l);
    }

    let genesis_path = g.string("prestate", "");
    let (statedb, chain_config, genesis_config): (Rc<StateDb>, Option<quorum_params::ChainConfig>, Genesis) = if !genesis_path.is_empty() {
        let gen = read_genesis(&genesis_path);
        let db = rawdb::new_memory_database();
        let block = gen.to_block(Some(db.clone()));
        let sdb = StateDatabase::new(db);
        let st = StateDb::new(block.root(), sdb).unwrap_or_else(|e| fatalf(e));
        let cc = gen.config.clone();
        (Rc::new(st), cc, gen)
    } else {
        let sdb = StateDatabase::new(rawdb::new_memory_database());
        (Rc::new(StateDb::new(Hash::ZERO, sdb).expect("empty state")), None, Genesis::default())
    };
    if !g.string("sender", "").is_empty() {
        sender = Address::from_hex(&g.string("sender", ""));
    }
    statedb.create_account(&sender);
    if !g.string("receiver", "").is_empty() {
        receiver = Address::from_hex(&g.string("receiver", ""));
    }

    let mut code: Vec<u8> = Vec::new();
    let code_file = g.string("codefile", "");
    let code_flag = g.string("code", "");
    // The '--code' or '--codefile' flag overrides code in state
    if !code_file.is_empty() || !code_flag.is_empty() {
        let hexcode: Vec<u8> = if !code_file.is_empty() {
            if code_file == "-" {
                // Try reading from stdin
                let mut b = Vec::new();
                if let Err(e) = std::io::Read::read_to_end(&mut std::io::stdin(), &mut b) {
                    println!("Could not load code from stdin: {e}");
                    std::process::exit(1);
                }
                b
            } else {
                // Codefile with hex assembly
                match std::fs::read(&code_file) {
                    Ok(b) => b,
                    Err(e) => {
                        println!("Could not load code from file: {}", go_io_err("open", &code_file, &e));
                        std::process::exit(1);
                    }
                }
            }
        } else {
            code_flag.clone().into_bytes()
        };
        let hexcode = trim_space(&hexcode);
        if hexcode.len() % 2 != 0 {
            println!("Invalid input length for hex data ({})", hexcode.len());
            std::process::exit(1);
        }
        code = from_hex(&String::from_utf8_lossy(hexcode));
    } else if !ctx.first().is_empty() {
        // EASM-file to compile
        let fnm = ctx.first();
        let src = read_file(fnm).map_err(AppError::new)?;
        let bin = asm::compile(fnm, &src, false).map_err(AppError::new)?;
        code = hex2bytes(&bin);
    }
    let mut initial_gas = g.uint64("gas", 10_000_000_000);
    if genesis_config.gas_limit != 0 {
        initial_gas = genesis_config.gas_limit;
    }
    let handle: quorum_vm::evm::StateHandle = statedb.clone();
    let mut runtime_config = Config {
        origin: sender,
        state: Some(handle),
        gas_limit: initial_gas,
        gas_price: Some(global_big(ctx, "price")),
        value: Some(global_big(ctx, "value")),
        difficulty: genesis_config.difficulty,
        time: Some(U256::from(genesis_config.timestamp)),
        coinbase: genesis_config.coinbase,
        block_number: Some(U256::from(genesis_config.number)),
        evm_config: quorum_vm::interpreter::Config {
            tracer: tracer.clone(),
            debug: g.bool("debug") || g.bool("json"),
            evm_interpreter: g.string("vm.evm", ""),
            ..Default::default()
        },
        ..Default::default()
    };
    runtime_config.chain_config = Some(Arc::new(match chain_config {
        Some(c) => c,
        None => (*quorum_params::ALL_ETHASH_PROTOCOL_CHANGES).clone(),
    }));

    let input_file = g.string("inputfile", "");
    let hex_input: Vec<u8> = if !input_file.is_empty() {
        match std::fs::read(&input_file) {
            Ok(b) => b,
            Err(e) => {
                println!("could not load input from file: {}", go_io_err("open", &input_file, &e));
                std::process::exit(1);
            }
        }
    } else {
        g.string("input", "").into_bytes()
    };
    let mut input = from_hex(&String::from_utf8_lossy(trim_space(&hex_input)));

    let mut exec: Box<dyn FnMut() -> ExecOut> = if g.bool("create") {
        let mut full = code.clone();
        full.append(&mut input);
        let cfg = runtime_config.clone();
        Box::new(move || {
            let (output, _addr, gas_left, err) = runtime::create(full.clone(), Some(cfg.clone()));
            (output, gas_left, err.map(|e| e.to_string()))
        })
    } else {
        if !code.is_empty() {
            statedb.set_code(&receiver, code.clone());
        }
        let mut cfg = runtime_config.clone();
        Box::new(move || {
            let (output, gas_left, err) = runtime::call(receiver, &input, &mut cfg);
            (output, gas_left, err.map(|e| e.to_string()))
        })
    };

    let ((output, left_over_gas, err), stats) = timed_exec(bench, &mut *exec);
    drop(exec);

    if g.bool("dump") {
        let _ = statedb.commit(true);
        let _ = statedb.intermediate_root(true);
        println!("{}", String::from_utf8_lossy(&statedb.dump(false, false, true)));
    }

    if g.bool("debug") {
        if let Some(l) = &debug_logger {
            eprintln!("#### TRACE ####");
            let l = l.lock().unwrap();
            let _ = write_trace(&mut std::io::stderr(), l.struct_logs());
        }
        eprintln!("#### LOGS ####");
        let _ = write_logs(&mut std::io::stderr(), &statedb.logs());
    }

    if bench || statdump {
        eprint!(
            "EVM gas used:    {}\nexecution time:  {}\nallocations:     {}\nallocated bytes: {}\n",
            initial_gas.wrapping_sub(left_over_gas),
            stats.time.go_string(),
            stats.allocs,
            stats.bytes_allocated
        );
    }
    if tracer.is_none() {
        println!("0x{}", hex::encode(&output));
        if let Some(e) = err {
            println!(" error: {e}");
        }
    }
    Ok(())
}

/// `bytes.TrimSpace` (ASCII whitespace; Unicode spaces only matter for valid UTF-8 input).
pub fn trim_space(b: &[u8]) -> &[u8] {
    if let Ok(s) = std::str::from_utf8(b) {
        let t = s.trim();
        let start = t.as_ptr() as usize - b.as_ptr() as usize;
        return &b[start..start + t.len()];
    }
    let mut a = 0;
    let mut e = b.len();
    while a < e && b[a].is_ascii_whitespace() {
        a += 1;
    }
    while e > a && b[e - 1].is_ascii_whitespace() {
        e -= 1;
    }
    &b[a..e]
}
