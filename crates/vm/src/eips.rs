//! Port of `core/vm/eips.go`.

use crate::gas::{GAS_FAST_STEP, GAS_QUICK_STEP};
use crate::gas_table::gas_sstore_eip2200;
use crate::jump_table::{max_stack, min_stack, JumpTable, Operation, OpResult};
use crate::instructions::{op_chain_id, op_self_balance};
use crate::opcodes::OpCode;
use crate::operations_acl::*;
use quorum_params::*;

/// The EIPs that can be activated through `EnableEIP`.
const ACTIVATORS: [i32; 4] = [2929, 2200, 1884, 1344];

/// EnableEIP enables the given EIP on the config.
/// This operation writes in-place, and callers need to ensure that the globally
/// defined jump tables are not polluted.
pub fn enable_eip(eip_num: i32, jt: &mut JumpTable) -> Result<(), String> {
    match eip_num {
        2929 => enable2929(jt),
        2200 => enable2200(jt),
        1884 => enable1884(jt),
        1344 => enable1344(jt),
        _ => return Err(format!("undefined eip {}", eip_num)),
    }
    Ok(())
}

pub fn valid_eip(eip_num: i32) -> bool {
    ACTIVATORS.contains(&eip_num)
}

/// ActivateableEips lists the activatable EIPs sorted as strings (like Go's `sort.Strings`).
pub fn activateable_eips() -> Vec<String> {
    let mut nums: Vec<String> = ACTIVATORS.iter().map(|k| k.to_string()).collect();
    nums.sort();
    nums
}

fn op(jt: &mut JumpTable, o: OpCode) -> &mut Operation {
    jt[o.0 as usize].as_mut().expect("opcode defined in jump table")
}

/// enable1884 applies EIP-1884 to the given jump table:
/// - Increase cost of BALANCE to 700
/// - Increase cost of EXTCODEHASH to 700
/// - Increase cost of SLOAD to 800
/// - Define SELFBALANCE, with cost GasFastStep (5)
pub fn enable1884(jt: &mut JumpTable) {
    // Gas cost changes
    op(jt, OpCode::SLOAD).constant_gas = SLOAD_GAS_EIP1884;
    op(jt, OpCode::BALANCE).constant_gas = BALANCE_GAS_EIP1884;
    op(jt, OpCode::EXTCODEHASH).constant_gas = EXTCODE_HASH_GAS_EIP1884;

    // New opcode
    jt[OpCode::SELFBALANCE.0 as usize] = Some(simple(op_self_balance, GAS_FAST_STEP, 0, 1));
}

fn simple(execute: fn(&mut u64, &mut crate::evm::Evm, &mut crate::interpreter::ScopeContext<'_>) -> OpResult, gas: u64, pops: usize, pushes: usize) -> Operation {
    Operation {
        execute,
        constant_gas: gas,
        dynamic_gas: None,
        min_stack: min_stack(pops, pushes),
        max_stack: max_stack(pops, pushes),
        memory_size: None,
        halts: false,
        jumps: false,
        writes: false,
        reverts: false,
        returns: false,
        plain: false,
    }
}

/// enable1344 applies EIP-1344 (ChainID Opcode)
/// - Adds an opcode that returns the current chain's EIP-155 unique identifier
pub fn enable1344(jt: &mut JumpTable) {
    // New opcode
    jt[OpCode::CHAINID.0 as usize] = Some(simple(op_chain_id, GAS_QUICK_STEP, 0, 1));
}

/// enable2200 applies EIP-2200 (Rebalance net-metered SSTORE)
pub fn enable2200(jt: &mut JumpTable) {
    op(jt, OpCode::SLOAD).constant_gas = SLOAD_GAS_EIP2200;
    op(jt, OpCode::SSTORE).dynamic_gas = Some(gas_sstore_eip2200);
}

/// enable2929 enables "EIP-2929: Gas cost increases for state access opcodes"
/// https://eips.ethereum.org/EIPS/eip-2929
pub fn enable2929(jt: &mut JumpTable) {
    op(jt, OpCode::SSTORE).dynamic_gas = Some(gas_sstore_eip2929);

    op(jt, OpCode::SLOAD).constant_gas = 0;
    op(jt, OpCode::SLOAD).dynamic_gas = Some(gas_sload_eip2929);

    op(jt, OpCode::EXTCODECOPY).constant_gas = WARM_STORAGE_READ_COST_EIP2929;
    op(jt, OpCode::EXTCODECOPY).dynamic_gas = Some(gas_ext_code_copy_eip2929);

    op(jt, OpCode::EXTCODESIZE).constant_gas = WARM_STORAGE_READ_COST_EIP2929;
    op(jt, OpCode::EXTCODESIZE).dynamic_gas = Some(gas_eip2929_account_check);

    op(jt, OpCode::EXTCODEHASH).constant_gas = WARM_STORAGE_READ_COST_EIP2929;
    op(jt, OpCode::EXTCODEHASH).dynamic_gas = Some(gas_eip2929_account_check);

    op(jt, OpCode::BALANCE).constant_gas = WARM_STORAGE_READ_COST_EIP2929;
    op(jt, OpCode::BALANCE).dynamic_gas = Some(gas_eip2929_account_check);

    op(jt, OpCode::CALL).constant_gas = WARM_STORAGE_READ_COST_EIP2929;
    op(jt, OpCode::CALL).dynamic_gas = Some(gas_call_eip2929);

    op(jt, OpCode::CALLCODE).constant_gas = WARM_STORAGE_READ_COST_EIP2929;
    op(jt, OpCode::CALLCODE).dynamic_gas = Some(gas_call_code_eip2929);

    op(jt, OpCode::STATICCALL).constant_gas = WARM_STORAGE_READ_COST_EIP2929;
    op(jt, OpCode::STATICCALL).dynamic_gas = Some(gas_static_call_eip2929);

    op(jt, OpCode::DELEGATECALL).constant_gas = WARM_STORAGE_READ_COST_EIP2929;
    op(jt, OpCode::DELEGATECALL).dynamic_gas = Some(gas_delegate_call_eip2929);

    // This was previously part of the dynamic cost, but we're using it as a constantGas
    // factor here
    op(jt, OpCode::SELFDESTRUCT).constant_gas = SELFDESTRUCT_GAS_EIP150;
    op(jt, OpCode::SELFDESTRUCT).dynamic_gas = Some(gas_selfdestruct_eip2929);
}
