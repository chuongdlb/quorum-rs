//! Port of `core/vm/gas_table.go`.

use crate::common::*;
use crate::errors::VmError;
use crate::evm::Evm;
use crate::gas::call_gas;
use crate::interpreter::ScopeContext;
use crate::memory::Memory;
use quorum_common::Hash;
use quorum_params::*;

type GasResult = Result<u64, VmError>;

/// memoryGasCost calculates the quadratic gas for memory expansion. It does so
/// only for the memory region that is expanded, not the total memory.
pub fn memory_gas_cost(mem: &mut Memory, new_mem_size: u64) -> GasResult {
    if new_mem_size == 0 {
        return Ok(0);
    }
    // The maximum that will fit in a uint64 is max_word_count - 1. Anything above
    // that will result in an overflow. Additionally, a newMemSize which results in
    // a newMemSizeWords larger than 0xFFFFFFFF will cause the square operation to
    // overflow. The constant 0x1FFFFFFFE0 is the highest number that can be used
    // without overflowing the gas calculation.
    if new_mem_size > 0x1FFFFFFFE0 {
        return Err(VmError::GasUintOverflow);
    }
    let new_mem_size_words = to_word_size(new_mem_size);
    let new_mem_size = new_mem_size_words * 32;

    if new_mem_size > mem.len() as u64 {
        let square = new_mem_size_words * new_mem_size_words;
        let lin_coef = new_mem_size_words * MEMORY_GAS;
        let quad_coef = square / QUAD_COEFF_DIV;
        let new_total_fee = lin_coef + quad_coef;

        let fee = new_total_fee - mem.last_gas_cost;
        mem.last_gas_cost = new_total_fee;

        return Ok(fee);
    }
    Ok(0)
}

/// memoryCopierGas creates the gas functions for the following opcodes, and takes
/// the stack position of the operand which determines the size of the data to copy
/// as argument:
/// CALLDATACOPY (stack position 2)
/// CODECOPY (stack position 2)
/// EXTCODECOPY (stack poition 3)
/// RETURNDATACOPY (stack position 2)
fn memory_copier_gas(scope: &mut ScopeContext<'_>, memory_size: u64, stackpos: usize) -> GasResult {
    // Gas for expanding the memory
    let gas = memory_gas_cost(&mut scope.memory, memory_size)?;
    // And gas for copying data, charged per word at param.CopyGas
    let (words, overflow) = u64_overflow(scope.stack.back(stackpos));
    if overflow {
        return Err(VmError::GasUintOverflow);
    }
    let (words, overflow) = safe_mul(to_word_size(words), COPY_GAS);
    if overflow {
        return Err(VmError::GasUintOverflow);
    }
    let (gas, overflow) = safe_add(gas, words);
    if overflow {
        return Err(VmError::GasUintOverflow);
    }
    Ok(gas)
}

pub fn gas_call_data_copy(_evm: &mut Evm, scope: &mut ScopeContext<'_>, memory_size: u64) -> GasResult {
    memory_copier_gas(scope, memory_size, 2)
}
pub fn gas_code_copy(_evm: &mut Evm, scope: &mut ScopeContext<'_>, memory_size: u64) -> GasResult {
    memory_copier_gas(scope, memory_size, 2)
}
pub fn gas_ext_code_copy(_evm: &mut Evm, scope: &mut ScopeContext<'_>, memory_size: u64) -> GasResult {
    memory_copier_gas(scope, memory_size, 3)
}
pub fn gas_return_data_copy(_evm: &mut Evm, scope: &mut ScopeContext<'_>, memory_size: u64) -> GasResult {
    memory_copier_gas(scope, memory_size, 2)
}

pub fn gas_sstore(evm: &mut Evm, scope: &mut ScopeContext<'_>, _memory_size: u64) -> GasResult {
    let contract_addr = scope.contract.address();
    let db = evm.get_dual_state_ref(&contract_addr);
    let (y, x) = (*scope.stack.back(1), *scope.stack.back(0));
    let current = db.get_state(&contract_addr, &to_hash(&x));
    // The legacy gas metering only takes into consideration the current state
    // Legacy rules should be applied if we are in Petersburg (removal of EIP-1283)
    // OR Constantinople is not active
    if evm.chain_rules.is_petersburg || !evm.chain_rules.is_constantinople {
        // This checks for 3 scenario's and calculates gas accordingly:
        //
        // 1. From a zero-value address to a non-zero value         (NEW VALUE)
        // 2. From a non-zero value address to a zero-value address (DELETE)
        // 3. From a non-zero to a non-zero                         (CHANGE)
        return if current == Hash::ZERO && !y.is_zero() {
            // 0 => non 0
            Ok(SSTORE_SET_GAS)
        } else if current != Hash::ZERO && y.is_zero() {
            // non 0 => 0
            evm.state_db.add_refund(SSTORE_REFUND_GAS);
            Ok(SSTORE_CLEAR_GAS)
        } else {
            // non 0 => non 0 (or 0 => 0)
            Ok(SSTORE_RESET_GAS)
        };
    }
    // The new gas metering is based on net gas costs (EIP-1283):
    //
    // 1. If current value equals new value (this is a no-op), 200 gas is deducted.
    // 2. If current value does not equal new value
    //   2.1. If original value equals current value (this storage slot has not been changed by the current execution context)
    //     2.1.1. If original value is 0, 20000 gas is deducted.
    // 	   2.1.2. Otherwise, 5000 gas is deducted. If new value is 0, add 15000 gas to refund counter.
    // 	2.2. If original value does not equal current value (this storage slot is dirty), 200 gas is deducted. Apply both of the following clauses.
    // 	  2.2.1. If original value is not 0
    //       2.2.1.1. If current value is 0 (also means that new value is not 0), remove 15000 gas from refund counter. We can prove that refund counter will never go below 0.
    //       2.2.1.2. If new value is 0 (also means that current value is not 0), add 15000 gas to refund counter.
    // 	  2.2.2. If original value equals new value (this storage slot is reset)
    //       2.2.2.1. If original value is 0, add 19800 gas to refund counter.
    // 	     2.2.2.2. Otherwise, add 4800 gas to refund counter.
    let value = to_hash(&y);
    if current == value {
        // noop (1)
        return Ok(NET_SSTORE_NOOP_GAS);
    }
    let original = evm.state_db.get_committed_state(&contract_addr, &to_hash(&x));
    if original == current {
        if original == Hash::ZERO {
            // create slot (2.1.1)
            return Ok(NET_SSTORE_INIT_GAS);
        }
        if value == Hash::ZERO {
            // delete slot (2.1.2b)
            evm.state_db.add_refund(NET_SSTORE_CLEAR_REFUND);
        }
        return Ok(NET_SSTORE_CLEAN_GAS); // write existing slot (2.1.2)
    }
    if original != Hash::ZERO {
        if current == Hash::ZERO {
            // recreate slot (2.2.1.1)
            evm.state_db.sub_refund(NET_SSTORE_CLEAR_REFUND);
        } else if value == Hash::ZERO {
            // delete slot (2.2.1.2)
            evm.state_db.add_refund(NET_SSTORE_CLEAR_REFUND);
        }
    }
    if original == value {
        if original == Hash::ZERO {
            // reset to original inexistent slot (2.2.2.1)
            evm.state_db.add_refund(NET_SSTORE_RESET_CLEAR_REFUND);
        } else {
            // reset to original existing slot (2.2.2.2)
            evm.state_db.add_refund(NET_SSTORE_RESET_REFUND);
        }
    }
    Ok(NET_SSTORE_DIRTY_GAS)
}

//  0. If *gasleft* is less than or equal to 2300, fail the current call.
//  1. If current value equals new value (this is a no-op), SLOAD_GAS is deducted.
//  2. If current value does not equal new value:
//     2.1. If original value equals current value (this storage slot has not been changed by the current execution context):
//     2.1.1. If original value is 0, SSTORE_SET_GAS (20K) gas is deducted.
//     2.1.2. Otherwise, SSTORE_RESET_GAS gas is deducted. If new value is 0, add SSTORE_CLEARS_SCHEDULE to refund counter.
//     2.2. If original value does not equal current value (this storage slot is dirty), SLOAD_GAS gas is deducted. Apply both of the following clauses:
//     2.2.1. If original value is not 0:
//     2.2.1.1. If current value is 0 (also means that new value is not 0), subtract SSTORE_CLEARS_SCHEDULE gas from refund counter.
//     2.2.1.2. If new value is 0 (also means that current value is not 0), add SSTORE_CLEARS_SCHEDULE gas to refund counter.
//     2.2.2. If original value equals new value (this storage slot is reset):
//     2.2.2.1. If original value is 0, add SSTORE_SET_GAS - SLOAD_GAS to refund counter.
//     2.2.2.2. Otherwise, add SSTORE_RESET_GAS - SLOAD_GAS gas to refund counter.
pub fn gas_sstore_eip2200(evm: &mut Evm, scope: &mut ScopeContext<'_>, _memory_size: u64) -> GasResult {
    // If we fail the minimum gas availability invariant, fail (0)
    if scope.contract.gas <= SSTORE_SENTRY_GAS_EIP2200 {
        return Err(VmError::other("not enough gas for reentrancy sentry"));
    }
    // Gas sentry honoured, do the actual gas calculation based on the stored value
    let contract_addr = scope.contract.address();
    let (y, x) = (*scope.stack.back(1), *scope.stack.back(0));
    let current = evm.state_db.get_state(&contract_addr, &to_hash(&x));
    let value = to_hash(&y);

    if current == value {
        // noop (1)
        return Ok(SLOAD_GAS_EIP2200);
    }
    let original = evm.state_db.get_committed_state(&contract_addr, &to_hash(&x));
    if original == current {
        if original == Hash::ZERO {
            // create slot (2.1.1)
            return Ok(SSTORE_SET_GAS_EIP2200);
        }
        if value == Hash::ZERO {
            // delete slot (2.1.2b)
            evm.state_db.add_refund(SSTORE_CLEARS_SCHEDULE_REFUND_EIP2200);
        }
        return Ok(SSTORE_RESET_GAS_EIP2200); // write existing slot (2.1.2)
    }
    if original != Hash::ZERO {
        if current == Hash::ZERO {
            // recreate slot (2.2.1.1)
            evm.state_db.sub_refund(SSTORE_CLEARS_SCHEDULE_REFUND_EIP2200);
        } else if value == Hash::ZERO {
            // delete slot (2.2.1.2)
            evm.state_db.add_refund(SSTORE_CLEARS_SCHEDULE_REFUND_EIP2200);
        }
    }
    if original == value {
        if original == Hash::ZERO {
            // reset to original inexistent slot (2.2.2.1)
            evm.state_db.add_refund(SSTORE_SET_GAS_EIP2200 - SLOAD_GAS_EIP2200);
        } else {
            // reset to original existing slot (2.2.2.2)
            evm.state_db.add_refund(SSTORE_RESET_GAS_EIP2200 - SLOAD_GAS_EIP2200);
        }
    }
    Ok(SLOAD_GAS_EIP2200) // dirty update (2.2)
}

fn make_gas_log(scope: &mut ScopeContext<'_>, memory_size: u64, n: u64) -> GasResult {
    let (requested_size, overflow) = u64_overflow(scope.stack.back(1));
    if overflow {
        return Err(VmError::GasUintOverflow);
    }

    let gas = memory_gas_cost(&mut scope.memory, memory_size)?;

    let (gas, overflow) = safe_add(gas, LOG_GAS);
    if overflow {
        return Err(VmError::GasUintOverflow);
    }
    let (gas, overflow) = safe_add(gas, n * LOG_TOPIC_GAS);
    if overflow {
        return Err(VmError::GasUintOverflow);
    }

    let (memory_size_gas, overflow) = safe_mul(requested_size, LOG_DATA_GAS);
    if overflow {
        return Err(VmError::GasUintOverflow);
    }
    let (gas, overflow) = safe_add(gas, memory_size_gas);
    if overflow {
        return Err(VmError::GasUintOverflow);
    }
    Ok(gas)
}

/// `makeGasLog(N)`.
pub fn gas_log<const N: u64>(_evm: &mut Evm, scope: &mut ScopeContext<'_>, memory_size: u64) -> GasResult {
    make_gas_log(scope, memory_size, N)
}

pub fn gas_sha3(_evm: &mut Evm, scope: &mut ScopeContext<'_>, memory_size: u64) -> GasResult {
    let gas = memory_gas_cost(&mut scope.memory, memory_size)?;
    let (word_gas, overflow) = u64_overflow(scope.stack.back(1));
    if overflow {
        return Err(VmError::GasUintOverflow);
    }
    let (word_gas, overflow) = safe_mul(to_word_size(word_gas), SHA3_WORD_GAS);
    if overflow {
        return Err(VmError::GasUintOverflow);
    }
    let (gas, overflow) = safe_add(gas, word_gas);
    if overflow {
        return Err(VmError::GasUintOverflow);
    }
    Ok(gas)
}

/// pureMemoryGascost is used by several operations, which aside from their
/// static cost have a dynamic cost which is solely based on the memory
/// expansion
pub fn pure_memory_gascost(_evm: &mut Evm, scope: &mut ScopeContext<'_>, memory_size: u64) -> GasResult {
    memory_gas_cost(&mut scope.memory, memory_size)
}

pub use pure_memory_gascost as gas_return;
pub use pure_memory_gascost as gas_revert;
pub use pure_memory_gascost as gas_mload;
pub use pure_memory_gascost as gas_mstore8;
pub use pure_memory_gascost as gas_mstore;
pub use pure_memory_gascost as gas_create;

pub fn gas_create2(_evm: &mut Evm, scope: &mut ScopeContext<'_>, memory_size: u64) -> GasResult {
    let gas = memory_gas_cost(&mut scope.memory, memory_size)?;
    let (word_gas, overflow) = u64_overflow(scope.stack.back(2));
    if overflow {
        return Err(VmError::GasUintOverflow);
    }
    let (word_gas, overflow) = safe_mul(to_word_size(word_gas), SHA3_WORD_GAS);
    if overflow {
        return Err(VmError::GasUintOverflow);
    }
    let (gas, overflow) = safe_add(gas, word_gas);
    if overflow {
        return Err(VmError::GasUintOverflow);
    }
    Ok(gas)
}

fn exp_byte_len(scope: &ScopeContext<'_>) -> u64 {
    // stack.data[stack.len()-2] is Back(1)
    ((scope.stack.back(1).bit_len() + 7) / 8) as u64
}

pub fn gas_exp_frontier(_evm: &mut Evm, scope: &mut ScopeContext<'_>, _memory_size: u64) -> GasResult {
    let exp_byte_len = exp_byte_len(scope);
    let gas = exp_byte_len * EXP_BYTE_FRONTIER; // no overflow check required. Max is 256 * ExpByte gas
    let (gas, overflow) = safe_add(gas, EXP_GAS);
    if overflow {
        return Err(VmError::GasUintOverflow);
    }
    Ok(gas)
}

pub fn gas_exp_eip158(_evm: &mut Evm, scope: &mut ScopeContext<'_>, _memory_size: u64) -> GasResult {
    let exp_byte_len = exp_byte_len(scope);
    let gas = exp_byte_len * EXP_BYTE_EIP158; // no overflow check required. Max is 256 * ExpByte gas
    let (gas, overflow) = safe_add(gas, EXP_GAS);
    if overflow {
        return Err(VmError::GasUintOverflow);
    }
    Ok(gas)
}

pub fn gas_call(evm: &mut Evm, scope: &mut ScopeContext<'_>, memory_size: u64) -> GasResult {
    let mut gas: u64 = 0;
    let transfers_value = !scope.stack.back(2).is_zero();
    let address = to_address(scope.stack.back(1));
    if evm.chain_rules.is_eip158 {
        if transfers_value && evm.get_dual_state_ref(&address).empty(&address) {
            gas += CALL_NEW_ACCOUNT_GAS;
        }
    } else if !evm.get_dual_state_ref(&address).exist(&address) {
        gas += CALL_NEW_ACCOUNT_GAS;
    }
    if transfers_value {
        gas += CALL_VALUE_TRANSFER_GAS;
    }
    let memory_gas = memory_gas_cost(&mut scope.memory, memory_size)?;
    let (g, overflow) = safe_add(gas, memory_gas);
    if overflow {
        return Err(VmError::GasUintOverflow);
    }
    gas = g;

    evm.call_gas_temp = call_gas(evm.chain_rules.is_eip150, scope.contract.gas, gas, scope.stack.back(0))?;
    let (g, overflow) = safe_add(gas, evm.call_gas_temp);
    if overflow {
        return Err(VmError::GasUintOverflow);
    }
    Ok(g)
}

pub fn gas_call_code(evm: &mut Evm, scope: &mut ScopeContext<'_>, memory_size: u64) -> GasResult {
    let memory_gas = memory_gas_cost(&mut scope.memory, memory_size)?;
    let mut gas: u64 = 0;
    if !scope.stack.back(2).is_zero() {
        gas += CALL_VALUE_TRANSFER_GAS;
    }
    let (g, overflow) = safe_add(gas, memory_gas);
    if overflow {
        return Err(VmError::GasUintOverflow);
    }
    gas = g;
    evm.call_gas_temp = call_gas(evm.chain_rules.is_eip150, scope.contract.gas, gas, scope.stack.back(0))?;
    let (g, overflow) = safe_add(gas, evm.call_gas_temp);
    if overflow {
        return Err(VmError::GasUintOverflow);
    }
    Ok(g)
}

pub fn gas_delegate_call(evm: &mut Evm, scope: &mut ScopeContext<'_>, memory_size: u64) -> GasResult {
    let gas = memory_gas_cost(&mut scope.memory, memory_size)?;
    evm.call_gas_temp = call_gas(evm.chain_rules.is_eip150, scope.contract.gas, gas, scope.stack.back(0))?;
    let (g, overflow) = safe_add(gas, evm.call_gas_temp);
    if overflow {
        return Err(VmError::GasUintOverflow);
    }
    Ok(g)
}

pub fn gas_static_call(evm: &mut Evm, scope: &mut ScopeContext<'_>, memory_size: u64) -> GasResult {
    let gas = memory_gas_cost(&mut scope.memory, memory_size)?;
    evm.call_gas_temp = call_gas(evm.chain_rules.is_eip150, scope.contract.gas, gas, scope.stack.back(0))?;
    let (g, overflow) = safe_add(gas, evm.call_gas_temp);
    if overflow {
        return Err(VmError::GasUintOverflow);
    }
    Ok(g)
}

pub fn gas_selfdestruct(evm: &mut Evm, scope: &mut ScopeContext<'_>, _memory_size: u64) -> GasResult {
    let mut gas: u64 = 0;
    // EIP150 homestead gas reprice fork:
    if evm.chain_rules.is_eip150 {
        gas = SELFDESTRUCT_GAS_EIP150;
        let address = to_address(scope.stack.back(0));

        if evm.chain_rules.is_eip158 {
            // if empty and transfers value
            if evm.state_db.empty(&address) && !evm.state_db.get_balance(&scope.contract.address()).is_zero() {
                gas += CREATE_BY_SELFDESTRUCT_GAS;
            }
        } else if !evm.state_db.exist(&address) {
            gas += CREATE_BY_SELFDESTRUCT_GAS;
        }
    }

    if !evm.state_db.has_suicided(&scope.contract.address()) {
        evm.state_db.add_refund(SELFDESTRUCT_REFUND_GAS);
    }
    Ok(gas)
}
