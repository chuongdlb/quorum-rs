//! `cmd/evm/staterunner.go`.

use crate::{read_file, AppError, Ctx};
use quorum_state::{go_json_indent_with, Dump};
use quorum_tests::StateTest;
use quorum_vm::interpreter::Config as VmConfig;
use quorum_vm::logger::{write_trace, JsonLogger, LogConfig, SharedTracer, StructLogger};
use serde::Serialize;
use std::sync::{Arc, Mutex};

/// StatetestResult contains the execution status after running a state test, any error that
/// might have occurred and a dump of the final state if requested.
#[derive(Serialize)]
struct StatetestResult {
    name: String,
    pass: bool,
    fork: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    error: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    state: Option<Dump>,
}

/// `stateTestCmd`
pub fn state_test_cmd(ctx: &Ctx) -> Result<(), AppError> {
    if ctx.first().is_empty() {
        return Err(AppError::new("path-to-test argument required"));
    }
    let g = &ctx.global;
    // Configure the EVM logger
    let config = LogConfig {
        disable_memory: g.bool("nomemory"),
        disable_stack: g.bool("nostack"),
        disable_storage: g.bool("nostorage"),
        disable_return_data: g.bool("noreturndata"),
        ..Default::default()
    };
    let machine = g.bool("json");
    let debug = g.bool("debug");
    let mut tracer: Option<SharedTracer> = None;
    let mut debugger: Option<Arc<Mutex<StructLogger>>> = None;
    if machine {
        tracer = Some(Arc::new(Mutex::new(JsonLogger::new(Some(&config), std::io::stderr()))));
    } else if debug {
        let l = Arc::new(Mutex::new(StructLogger::new(Some(&config))));
        tracer = Some(l.clone());
        debugger = Some(l);
    }
    // Load the test content from the input file
    let src = read_file(ctx.first()).map_err(AppError::new)?;
    let tests: serde_json::Value = quorum_core::gojson::parse_value(&src).map_err(AppError::new)?;
    let tests = tests.as_object().ok_or_else(|| AppError::new("json: cannot unmarshal non-object into Go value of type map[string]tests.StateTest"))?;
    let mut parsed = Vec::with_capacity(tests.len());
    for (key, v) in tests {
        parsed.push((key.clone(), StateTest::from_value(v).map_err(AppError::new)?));
    }
    // Iterate over all the tests, run them and aggregate the results
    let cfg = VmConfig { tracer, debug: debug || machine, ..Default::default() };
    let mut results: Vec<StatetestResult> = Vec::new();
    for (key, test) in &parsed {
        for st in test.subtests() {
            // Run the test and aggregate the result
            let mut result = StatetestResult { name: key.clone(), pass: true, fork: st.fork.clone(), error: String::new(), state: None };
            let run = test.run(&st, cfg.clone());
            let (state, err) = match run {
                Ok(s) => (Some(s), None),
                Err((s, e)) => (s, Some(e)),
            };
            // print state root for evmlab tracing
            if machine {
                if let Some(s) = &state {
                    eprintln!("{{\"stateRoot\": \"{}\"}}", hex::encode(s.intermediate_root(false).as_bytes()));
                }
            }
            if let Some(e) = err {
                // Test failed, mark as so and dump any state to aid debugging
                result.pass = false;
                result.error = e;
                if g.bool("dump") {
                    if let Some(s) = &state {
                        result.state = Some(s.raw_dump(false, false, true));
                    }
                }
            }
            results.push(result);

            // Print any structured logs collected
            if debug {
                if let Some(d) = &debugger {
                    eprintln!("#### TRACE ####");
                    let d = d.lock().unwrap();
                    let _ = write_trace(&mut std::io::stderr(), d.struct_logs());
                }
            }
        }
    }
    println!("{}", go_json_indent_with(&results, b"  "));
    Ok(())
}
