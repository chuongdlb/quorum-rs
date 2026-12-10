//! Minimal `evm run` driver (`cmd/evm/runner.go: runCmd` without genesis/tracing) used for the
//! CPU/RSS comparison against the Go `evm` binary:
//!
//!   evm_run --codefile code.hex --gas N [--input hex] [--statdump] run
//!
//! Prints `0x<return data>` (and ` error: ...`), and with `--statdump` the gas used on stderr.

use quorum_common::{Address, U256};
use quorum_vm::interface::{MinimalApiState, StateDB};
use quorum_vm::memstate::MemoryStateDB;
use quorum_vm::runtime::{self, Config};
use std::rc::Rc;

fn bytes_to_address(b: &[u8]) -> Address {
    let mut a = [0u8; 20];
    a[20 - b.len()..].copy_from_slice(b);
    Address(a)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (mut code, mut gas, mut input, mut statdump) = (Vec::new(), 10_000_000_000u64, Vec::new(), false);
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--code" => {
                i += 1;
                code = hex::decode(args[i].trim()).unwrap();
            }
            "--codefile" => {
                i += 1;
                code = hex::decode(std::fs::read_to_string(&args[i]).unwrap().trim()).unwrap();
            }
            "--gas" => {
                i += 1;
                gas = args[i].parse().unwrap();
            }
            "--input" => {
                i += 1;
                input = hex::decode(args[i].trim()).unwrap();
            }
            "--statdump" => statdump = true,
            _ => {}
        }
        i += 1;
    }
    let sender = bytes_to_address(b"sender");
    let receiver = bytes_to_address(b"receiver");
    let state = Rc::new(MemoryStateDB::new());
    state.create_account(&sender);
    if !code.is_empty() {
        state.set_code(&receiver, code);
    }
    let mut cfg = Config {
        origin: sender,
        state: Some(state),
        gas_limit: gas,
        gas_price: Some(U256::ZERO),
        value: Some(U256::ZERO),
        difficulty: Some(U256::ZERO),
        time: Some(U256::ZERO),
        block_number: Some(U256::ZERO),
        chain_config: Some(std::sync::Arc::new(quorum_params::ALL_ETHASH_PROTOCOL_CHANGES.clone())),
        ..Default::default()
    };
    let (out, left, err) = runtime::call(receiver, &input, &mut cfg);
    if statdump {
        eprintln!("EVM gas used:    {}", gas - left);
    }
    println!("0x{}", hex::encode(out));
    if let Some(e) = err {
        println!(" error: {}", e);
    }
}
