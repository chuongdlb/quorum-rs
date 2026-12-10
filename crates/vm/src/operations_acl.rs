//! Port of `core/vm/operations_acl.go` (EIP-2929 gas calculations).

use crate::common::*;
use crate::errors::VmError;
use crate::evm::Evm;
use crate::gas_table::*;
use crate::interpreter::ScopeContext;
use quorum_common::Hash;
use quorum_params::*;

pub const COLD_ACCOUNT_ACCESS_COST_EIP2929: u64 = 2600; // COLD_ACCOUNT_ACCESS_COST
pub const COLD_SLOAD_COST_EIP2929: u64 = 2100; // COLD_SLOAD_COST
pub const WARM_STORAGE_READ_COST_EIP2929: u64 = 100; // WARM_STORAGE_READ_COST

type GasResult = Result<u64, VmError>;

/// gasSStoreEIP2929 implements gas cost for SSTORE according to EIP-2929
///
/// When calling SSTORE, check if the (address, storage_key) pair is in accessed_storage_keys.
/// If it is not, charge an additional COLD_SLOAD_COST gas, and add the pair to accessed_storage_keys.
/// Additionally, modify the parameters defined in EIP 2200 as follows:
///
/// Parameter 	Old value 	New value
/// SLOAD_GAS 	800 	= WARM_STORAGE_READ_COST
/// SSTORE_RESET_GAS 	5000 	5000 - COLD_SLOAD_COST
///
/// The other parameters defined in EIP 2200 are unchanged.
/// see gasSStoreEIP2200(...) in core/vm/gas_table.go for more info about how EIP 2200 is specified
pub fn gas_sstore_eip2929(evm: &mut Evm, scope: &mut ScopeContext<'_>, _memory_size: u64) -> GasResult {
    // If we fail the minimum gas availability invariant, fail (0)
    if scope.contract.gas <= SSTORE_SENTRY_GAS_EIP2200 {
        return Err(VmError::other("not enough gas for reentrancy sentry"));
    }
    // Gas sentry honoured, do the actual gas calculation based on the stored value
    let contract_addr = scope.contract.address();
    let y = *scope.stack.back(1);
    let x = *scope.stack.back(0);
    let slot = to_hash(&x);
    let current = evm.state_db.get_state(&contract_addr, &slot);
    let mut cost: u64 = 0;
    // Check slot presence in the access list
    let (addr_present, slot_present) = evm.state_db.slot_in_access_list(&contract_addr, &slot);
    if !slot_present {
        cost = COLD_SLOAD_COST_EIP2929;
        // If the caller cannot afford the cost, this change will be rolled back
        evm.state_db.add_slot_to_access_list(&contract_addr, &slot);
        if !addr_present {
            // Once we're done with YOLOv2 and schedule this for mainnet, might
            // be good to remove this panic here, which is just really a
            // canary to have during testing
            panic!("impossible case: address was not present in access list during sstore op");
        }
    }
    let value = to_hash(&y);

    if current == value {
        // noop (1)
        // EIP 2200 original clause:
        //		return params.SloadGasEIP2200, nil
        return Ok(cost + WARM_STORAGE_READ_COST_EIP2929); // SLOAD_GAS
    }
    let original = evm.state_db.get_committed_state(&contract_addr, &slot);
    if original == current {
        if original == Hash::ZERO {
            // create slot (2.1.1)
            return Ok(cost + SSTORE_SET_GAS_EIP2200);
        }
        if value == Hash::ZERO {
            // delete slot (2.1.2b)
            evm.state_db.add_refund(SSTORE_CLEARS_SCHEDULE_REFUND_EIP2200);
        }
        // EIP-2200 original clause:
        //		return params.SstoreResetGasEIP2200, nil // write existing slot (2.1.2)
        return Ok(cost + (SSTORE_RESET_GAS_EIP2200 - COLD_SLOAD_COST_EIP2929)); // write existing slot (2.1.2)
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
            // EIP 2200 Original clause:
            //evm.StateDB.AddRefund(params.SstoreSetGasEIP2200 - params.SloadGasEIP2200)
            evm.state_db.add_refund(SSTORE_SET_GAS_EIP2200 - WARM_STORAGE_READ_COST_EIP2929);
        } else {
            // reset to original existing slot (2.2.2.2)
            // EIP 2200 Original clause:
            //	evm.StateDB.AddRefund(params.SstoreResetGasEIP2200 - params.SloadGasEIP2200)
            // - SSTORE_RESET_GAS redefined as (5000 - COLD_SLOAD_COST)
            // - SLOAD_GAS redefined as WARM_STORAGE_READ_COST
            // Final: (5000 - COLD_SLOAD_COST) - WARM_STORAGE_READ_COST
            evm.state_db.add_refund((SSTORE_RESET_GAS_EIP2200 - COLD_SLOAD_COST_EIP2929) - WARM_STORAGE_READ_COST_EIP2929);
        }
    }
    // EIP-2200 original clause:
    //return params.SloadGasEIP2200, nil // dirty update (2.2)
    Ok(cost + WARM_STORAGE_READ_COST_EIP2929) // dirty update (2.2)
}

/// gasSLoadEIP2929 calculates dynamic gas for SLOAD according to EIP-2929
/// For SLOAD, if the (address, storage_key) pair (where address is the address of the contract
/// whose storage is being read) is not yet in accessed_storage_keys,
/// charge 2100 gas and add the pair to accessed_storage_keys.
/// If the pair is already in accessed_storage_keys, charge 100 gas.
pub fn gas_sload_eip2929(evm: &mut Evm, scope: &mut ScopeContext<'_>, _memory_size: u64) -> GasResult {
    let slot = to_hash(scope.stack.back(0));
    let addr = scope.contract.address();
    // Check slot presence in the access list
    let (_, slot_present) = evm.state_db.slot_in_access_list(&addr, &slot);
    if !slot_present {
        // If the caller cannot afford the cost, this change will be rolled back
        // If he does afford it, we can skip checking the same thing later on, during execution
        evm.state_db.add_slot_to_access_list(&addr, &slot);
        return Ok(COLD_SLOAD_COST_EIP2929);
    }
    Ok(WARM_STORAGE_READ_COST_EIP2929)
}

/// gasExtCodeCopyEIP2929 implements extcodecopy according to EIP-2929
/// EIP spec:
/// > If the target is not in accessed_addresses,
/// > charge COLD_ACCOUNT_ACCESS_COST gas, and add the address to accessed_addresses.
/// > Otherwise, charge WARM_STORAGE_READ_COST gas.
pub fn gas_ext_code_copy_eip2929(evm: &mut Evm, scope: &mut ScopeContext<'_>, memory_size: u64) -> GasResult {
    // memory expansion first (dynamic part of pre-2929 implementation)
    let gas = gas_ext_code_copy(evm, scope, memory_size)?;
    let addr = to_address(scope.stack.back(0));
    // Check slot presence in the access list
    if !evm.state_db.address_in_access_list(&addr) {
        evm.state_db.add_address_to_access_list(&addr);
        // We charge (cold-warm), since 'warm' is already charged as constantGas
        let (gas, overflow) = safe_add(gas, COLD_ACCOUNT_ACCESS_COST_EIP2929 - WARM_STORAGE_READ_COST_EIP2929);
        if overflow {
            return Err(VmError::GasUintOverflow);
        }
        return Ok(gas);
    }
    Ok(gas)
}

/// gasEip2929AccountCheck checks whether the first stack item (as address) is present in the access list.
/// If it is, this method returns '0', otherwise 'cold-warm' gas, presuming that the opcode using it
/// is also using 'warm' as constant factor.
/// This method is used by:
/// - extcodehash,
/// - extcodesize,
/// - (ext) balance
pub fn gas_eip2929_account_check(evm: &mut Evm, scope: &mut ScopeContext<'_>, _memory_size: u64) -> GasResult {
    let addr = to_address(scope.stack.back(0));
    // Check slot presence in the access list
    if !evm.state_db.address_in_access_list(&addr) {
        // If the caller cannot afford the cost, this change will be rolled back
        evm.state_db.add_address_to_access_list(&addr);
        // The warm storage read cost is already charged as constantGas
        return Ok(COLD_ACCOUNT_ACCESS_COST_EIP2929 - WARM_STORAGE_READ_COST_EIP2929);
    }
    Ok(0)
}

type OldCalc = fn(&mut Evm, &mut ScopeContext<'_>, u64) -> GasResult;

fn call_variant_gas_call_eip2929(old_calculator: OldCalc, evm: &mut Evm, scope: &mut ScopeContext<'_>, memory_size: u64) -> GasResult {
    let addr = to_address(scope.stack.back(1));
    // Check slot presence in the access list
    let warm_access = evm.state_db.address_in_access_list(&addr);
    // The WarmStorageReadCostEIP2929 (100) is already deducted in the form of a constant cost, so
    // the cost to charge for cold access, if any, is Cold - Warm
    let cold_cost = COLD_ACCOUNT_ACCESS_COST_EIP2929 - WARM_STORAGE_READ_COST_EIP2929;
    if !warm_access {
        evm.state_db.add_address_to_access_list(&addr);
        // Charge the remaining difference here already, to correctly calculate available
        // gas for call
        if !scope.contract.use_gas(cold_cost) {
            return Err(VmError::OutOfGas);
        }
    }
    // Now call the old calculator, which takes into account
    // - create new account
    // - transfer value
    // - memory expansion
    // - 63/64ths rule
    let r = old_calculator(evm, scope, memory_size);
    if warm_access || r.is_err() {
        return r;
    }
    let gas = r.unwrap();
    // In case of a cold access, we temporarily add the cold charge back, and also
    // add it to the returned gas. By adding it to the return, it will be charged
    // outside of this function, as part of the dynamic gas, and that will make it
    // also become correctly reported to tracers.
    scope.contract.gas += cold_cost;
    Ok(gas + cold_cost)
}

pub fn gas_call_eip2929(evm: &mut Evm, scope: &mut ScopeContext<'_>, memory_size: u64) -> GasResult {
    call_variant_gas_call_eip2929(gas_call, evm, scope, memory_size)
}
pub fn gas_delegate_call_eip2929(evm: &mut Evm, scope: &mut ScopeContext<'_>, memory_size: u64) -> GasResult {
    call_variant_gas_call_eip2929(gas_delegate_call, evm, scope, memory_size)
}
pub fn gas_static_call_eip2929(evm: &mut Evm, scope: &mut ScopeContext<'_>, memory_size: u64) -> GasResult {
    call_variant_gas_call_eip2929(gas_static_call, evm, scope, memory_size)
}
pub fn gas_call_code_eip2929(evm: &mut Evm, scope: &mut ScopeContext<'_>, memory_size: u64) -> GasResult {
    call_variant_gas_call_eip2929(gas_call_code, evm, scope, memory_size)
}

pub fn gas_selfdestruct_eip2929(evm: &mut Evm, scope: &mut ScopeContext<'_>, _memory_size: u64) -> GasResult {
    let mut gas: u64 = 0;
    let address = to_address(scope.stack.back(0));
    if !evm.state_db.address_in_access_list(&address) {
        // If the caller cannot afford the cost, this change will be rolled back
        evm.state_db.add_address_to_access_list(&address);
        gas = COLD_ACCOUNT_ACCESS_COST_EIP2929;
    }
    // if empty and transfers value
    if evm.state_db.empty(&address) && !evm.state_db.get_balance(&scope.contract.address()).is_zero() {
        gas += CREATE_BY_SELFDESTRUCT_GAS;
    }
    if !evm.state_db.has_suicided(&scope.contract.address()) {
        evm.state_db.add_refund(SELFDESTRUCT_REFUND_GAS);
    }
    Ok(gas)
}
