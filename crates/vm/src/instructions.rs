//! Port of `core/vm/instructions.go`.

use crate::common::*;
use crate::errors::VmError;
use crate::evm::Evm;
use crate::interpreter::ScopeContext;
use crate::jump_table::OpResult;
use crate::uint;
use quorum_common::{keccak256, Address, U256};
use quorum_params::CALL_STIPEND;
use crate::ext::Log;

#[inline(always)]
fn ok() -> OpResult {
    Ok(())
}

#[inline(always)]
pub fn op_add(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let x = scope.stack.pop();
    let y = scope.stack.peek();
    *y = x.wrapping_add(*y);
    ok()
}

#[inline(always)]
pub fn op_sub(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let x = scope.stack.pop();
    let y = scope.stack.peek();
    *y = x.wrapping_sub(*y);
    ok()
}

pub fn op_mul(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let x = scope.stack.pop();
    let y = scope.stack.peek();
    *y = x.wrapping_mul(*y);
    ok()
}

pub fn op_div(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let x = scope.stack.pop();
    let y = scope.stack.peek();
    *y = uint::div(x, *y);
    ok()
}

pub fn op_sdiv(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let x = scope.stack.pop();
    let y = scope.stack.peek();
    *y = uint::sdiv(x, *y);
    ok()
}

pub fn op_mod(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let x = scope.stack.pop();
    let y = scope.stack.peek();
    *y = uint::rem(x, *y);
    ok()
}

pub fn op_smod(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let x = scope.stack.pop();
    let y = scope.stack.peek();
    *y = uint::smod(x, *y);
    ok()
}

pub fn op_exp(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let base = scope.stack.pop();
    let exponent = scope.stack.peek();
    *exponent = uint::exp(base, *exponent);
    ok()
}

pub fn op_sign_extend(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let back = scope.stack.pop();
    let num = scope.stack.peek();
    *num = uint::extend_sign(*num, &back);
    ok()
}

pub fn op_not(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let x = scope.stack.peek();
    *x = !*x;
    ok()
}

#[inline(always)]
fn set_bool(y: &mut U256, b: bool) {
    *y = if b { U256::from(1u8) } else { U256::ZERO };
}

#[inline(always)]
pub fn op_lt(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let x = scope.stack.pop();
    let y = scope.stack.peek();
    set_bool(y, x < *y);
    ok()
}

#[inline(always)]
pub fn op_gt(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let x = scope.stack.pop();
    let y = scope.stack.peek();
    set_bool(y, x > *y);
    ok()
}

pub fn op_slt(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let x = scope.stack.pop();
    let y = scope.stack.peek();
    set_bool(y, uint::slt(&x, y));
    ok()
}

pub fn op_sgt(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let x = scope.stack.pop();
    let y = scope.stack.peek();
    set_bool(y, uint::sgt(&x, y));
    ok()
}

#[inline(always)]
pub fn op_eq(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let x = scope.stack.pop();
    let y = scope.stack.peek();
    set_bool(y, x == *y);
    ok()
}

#[inline(always)]
pub fn op_iszero(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let x = scope.stack.peek();
    let z = x.is_zero();
    set_bool(x, z);
    ok()
}

#[inline(always)]
pub fn op_and(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let x = scope.stack.pop();
    let y = scope.stack.peek();
    *y = x & *y;
    ok()
}

pub fn op_or(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let x = scope.stack.pop();
    let y = scope.stack.peek();
    *y = x | *y;
    ok()
}

pub fn op_xor(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let x = scope.stack.pop();
    let y = scope.stack.peek();
    *y = x ^ *y;
    ok()
}

pub fn op_byte(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let th = scope.stack.pop();
    let val = scope.stack.peek();
    *val = uint::byte(&th, val);
    ok()
}

pub fn op_addmod(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let x = scope.stack.pop();
    let y = scope.stack.pop();
    let z = scope.stack.peek();
    *z = uint::addmod(x, y, *z);
    ok()
}

pub fn op_mulmod(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let x = scope.stack.pop();
    let y = scope.stack.pop();
    let z = scope.stack.peek();
    *z = uint::mulmod(x, y, *z);
    ok()
}

/// opSHL implements Shift Left
/// The SHL instruction (shift left) pops 2 values from the stack, first arg1 and then arg2,
/// and pushes on the stack arg2 shifted to the left by arg1 number of bits.
pub fn op_shl(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    // Note, second operand is left in the stack; accumulate result into it, and no need to push it afterwards
    let shift = scope.stack.pop();
    let value = scope.stack.peek();
    if is_u64(&shift) && low_u64(&shift) < 256 {
        *value = *value << (low_u64(&shift) as usize);
    } else {
        *value = U256::ZERO;
    }
    ok()
}

/// opSHR implements Logical Shift Right
/// The SHR instruction (logical shift right) pops 2 values from the stack, first arg1 and then arg2,
/// and pushes on the stack arg2 shifted to the right by arg1 number of bits with zero fill.
pub fn op_shr(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    // Note, second operand is left in the stack; accumulate result into it, and no need to push it afterwards
    let shift = scope.stack.pop();
    let value = scope.stack.peek();
    if is_u64(&shift) && low_u64(&shift) < 256 {
        *value = *value >> (low_u64(&shift) as usize);
    } else {
        *value = U256::ZERO;
    }
    ok()
}

/// opSAR implements Arithmetic Shift Right
/// The SAR instruction (arithmetic shift right) pops 2 values from the stack, first arg1 and then arg2,
/// and pushes on the stack arg2 shifted to the right by arg1 number of bits with sign extension.
pub fn op_sar(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let shift = scope.stack.pop();
    let value = scope.stack.peek();
    if !is_u64(&shift) || low_u64(&shift) > 256 {
        if !uint::is_neg(value) {
            *value = U256::ZERO;
        } else {
            // Max negative shift: all bits set
            *value = U256::MAX;
        }
        return ok();
    }
    let n = low_u64(&shift) as usize;
    *value = uint::srsh(*value, n);
    ok()
}

pub fn op_sha3(_pc: &mut u64, evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let offset = scope.stack.pop();
    let size = scope.stack.peek();
    let data = scope.memory.get_ptr(low_u64(&offset), low_u64(size));
    let hash = {
        use keccak_asm::Digest;
        let mut k = keccak_asm::Keccak256::new();
        k.update(data);
        quorum_common::Hash(k.finalize().into())
    };

    if evm.vm_config.enable_preimage_recording {
        evm.state_db.add_preimage(&hash, data);
    }

    *size = from_hash(&hash);
    ok()
}

pub fn op_address(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let a = from_address(&scope.contract.address());
    scope.stack.push(a);
    ok()
}

pub fn op_balance(_pc: &mut u64, evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let slot = scope.stack.peek();
    let address = to_address(slot);
    *slot = evm.get_dual_state(&address).get_balance(&address); // Quorum: get public/private state db based on addr
    ok()
}

pub fn op_origin(_pc: &mut u64, evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    scope.stack.push(from_address(&evm.tx_context.origin));
    ok()
}

pub fn op_caller(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let a = from_address(&scope.contract.caller());
    scope.stack.push(a);
    ok()
}

pub fn op_call_value(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let v = *scope.contract.value();
    scope.stack.push(v);
    ok()
}

pub fn op_call_data_load(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let x = scope.stack.peek();
    let (offset, overflow) = u64_overflow(x);
    if !overflow {
        let mut word = [0u8; 32];
        copy_padded(&scope.contract.input, offset, &mut word);
        *x = U256::from_be_bytes(word);
    } else {
        *x = U256::ZERO;
    }
    ok()
}

pub fn op_call_data_size(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let n = scope.contract.input.len() as u64;
    scope.stack.push(U256::from(n));
    ok()
}

pub fn op_call_data_copy(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let mem_offset = scope.stack.pop();
    let data_offset = scope.stack.pop();
    let length = scope.stack.pop();
    let (mut data_offset64, overflow) = u64_overflow(&data_offset);
    if overflow {
        data_offset64 = 0xffffffffffffffff;
    }
    // These values are checked for overflow during gas cost calculation
    let mem_offset64 = low_u64(&mem_offset);
    let length64 = low_u64(&length);
    scope.memory.set_padded(mem_offset64, length64, &scope.contract.input, data_offset64);
    ok()
}

pub fn op_return_data_size(_pc: &mut u64, evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    scope.stack.push(U256::from(evm.return_data.len() as u64));
    ok()
}

pub fn op_return_data_copy(_pc: &mut u64, evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let mem_offset = scope.stack.pop();
    let data_offset = scope.stack.pop();
    let length = scope.stack.pop();

    let (offset64, overflow) = u64_overflow(&data_offset);
    if overflow {
        return Err(VmError::ReturnDataOutOfBounds);
    }
    // we can reuse dataOffset now (aliasing it for clarity)
    let end = data_offset.wrapping_add(length);
    // Go: Add wraps at 2^256 and the overflow check is on the (wrapped) sum.
    let (end64, overflow) = u64_overflow(&end);
    if overflow || (evm.return_data.len() as u64) < end64 {
        return Err(VmError::ReturnDataOutOfBounds);
    }
    scope.memory.set(low_u64(&mem_offset), low_u64(&length), &evm.return_data[offset64 as usize..end64 as usize]);
    ok()
}

pub fn op_ext_code_size(_pc: &mut u64, evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let slot = scope.stack.peek();
    let addr = to_address(slot);
    // Quorum: get public/private state db based on addr
    *slot = U256::from(evm.get_dual_state(&addr).get_code_size(&addr) as u64);
    ok()
}

pub fn op_code_size(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let l = U256::from(scope.contract.code.len() as u64);
    scope.stack.push(l);
    ok()
}

pub fn op_code_copy(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let mem_offset = scope.stack.pop();
    let code_offset = scope.stack.pop();
    let length = scope.stack.pop();
    let (mut uint64_code_offset, overflow) = u64_overflow(&code_offset);
    if overflow {
        uint64_code_offset = 0xffffffffffffffff;
    }
    let code = scope.contract.code.clone();
    scope.memory.set_padded(low_u64(&mem_offset), low_u64(&length), &code, uint64_code_offset);
    ok()
}

pub fn op_ext_code_copy(_pc: &mut u64, evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let a = scope.stack.pop();
    let mem_offset = scope.stack.pop();
    let code_offset = scope.stack.pop();
    let length = scope.stack.pop();
    let (mut uint64_code_offset, overflow) = u64_overflow(&code_offset);
    if overflow {
        uint64_code_offset = 0xffffffffffffffff;
    }
    let addr = to_address(&a);
    let code = evm.get_dual_state(&addr).get_code(&addr); // Quorum: get public/private state db based on addr
    scope.memory.set_padded(low_u64(&mem_offset), low_u64(&length), &code, uint64_code_offset);
    ok()
}

/// opExtCodeHash returns the code hash of a specified account.
/// There are several cases when the function is called, while we can relay everything
/// to `state.GetCodeHash` function to ensure the correctness.
///
///	(1) Caller tries to get the code hash of a normal contract account, state
///
/// should return the relative code hash and set it as the result.
///
///	(2) Caller tries to get the code hash of a non-existent account, state should
///
/// return common.Hash{} and zero will be set as the result.
///
///	(3) Caller tries to get the code hash for an account without contract code,
///
/// state should return emptyCodeHash(0xc5d246...) as the result.
///
///	(4) Caller tries to get the code hash of a precompiled account, the result
///
/// should be zero or emptyCodeHash.
///
/// It is worth noting that in order to avoid unnecessary create and clean,
/// all precompile accounts on mainnet have been transferred 1 wei, so the return
/// here should be emptyCodeHash.
/// If the precompile account is not transferred any amount on a private or
/// customized chain, the return value will be zero.
///
///	(5) Caller tries to get the code hash for an account which is marked as suicided
///
/// in the current transaction, the code hash of this account should be returned.
///
///	(6) Caller tries to get the code hash for an account which is marked as deleted,
///
/// this account should be regarded as a non-existent account and zero should be returned.
pub fn op_ext_code_hash(_pc: &mut u64, evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let slot = scope.stack.peek();
    let address = to_address(slot);
    let state_db = evm.get_dual_state(&address);
    if state_db.empty(&address) {
        *slot = U256::ZERO;
    } else {
        *slot = from_hash(&state_db.get_code_hash(&address));
    }
    ok()
}

pub fn op_gasprice(_pc: &mut u64, evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    scope.stack.push(evm.tx_context.gas_price);
    ok()
}

pub fn op_blockhash(_pc: &mut u64, evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let num = scope.stack.peek();
    let (num64, overflow) = u64_overflow(num);
    if overflow {
        *num = U256::ZERO;
        return ok();
    }
    let upper = low_u64(&evm.context.block_number);
    let lower = if upper < 257 { 0 } else { upper - 256 };
    if num64 >= lower && num64 < upper {
        *num = from_hash(&(evm.context.get_hash)(num64));
    } else {
        *num = U256::ZERO;
    }
    ok()
}

pub fn op_coinbase(_pc: &mut u64, evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    scope.stack.push(from_address(&evm.context.coinbase));
    ok()
}

pub fn op_timestamp(_pc: &mut u64, evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    scope.stack.push(evm.context.time);
    ok()
}

pub fn op_number(_pc: &mut u64, evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    scope.stack.push(evm.context.block_number);
    ok()
}

pub fn op_difficulty(_pc: &mut u64, evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    scope.stack.push(evm.context.difficulty);
    ok()
}

pub fn op_gas_limit(_pc: &mut u64, evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    scope.stack.push(U256::from(evm.context.gas_limit));
    ok()
}

#[inline(always)]
pub fn op_pop(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    scope.stack.pop();
    ok()
}

pub fn op_mload(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let v = scope.stack.peek();
    let offset = low_u64(v);
    let bytes = scope.memory.get_ptr(offset, 32);
    *v = U256::from_be_slice(bytes);
    ok()
}

pub fn op_mstore(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    // pop value of the stack
    let m_start = scope.stack.pop();
    let val = scope.stack.pop();
    scope.memory.set32(low_u64(&m_start), &val);
    ok()
}

pub fn op_mstore8(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let off = scope.stack.pop();
    let val = scope.stack.pop();
    scope.memory.set_byte(low_u64(&off), low_u64(&val) as u8);
    ok()
}

pub fn op_sload(_pc: &mut u64, evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let caddr = scope.contract.address();
    let loc = scope.stack.peek();
    let hash = to_hash(loc);
    let val = evm.get_dual_state(&caddr).get_state(&caddr, &hash); // Quorum: get public/private state db based on addr
    *loc = from_hash(&val);
    ok()
}

pub fn op_sstore(_pc: &mut u64, evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let loc = scope.stack.pop();
    let val = scope.stack.pop();
    // Quorum: get public/private state db based on addr
    let caddr = scope.contract.address();
    evm.get_dual_state(&caddr).set_state(&caddr, &to_hash(&loc), &to_hash(&val));
    ok()
}

#[inline(always)]
pub fn op_jump(pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let pos = scope.stack.pop();
    if !scope.contract.valid_jumpdest(&pos) {
        return Err(VmError::InvalidJump);
    }
    *pc = low_u64(&pos);
    ok()
}

#[inline(always)]
pub fn op_jumpi(pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let pos = scope.stack.pop();
    let cond = scope.stack.pop();
    if !cond.is_zero() {
        if !scope.contract.valid_jumpdest(&pos) {
            return Err(VmError::InvalidJump);
        }
        *pc = low_u64(&pos);
    } else {
        *pc += 1;
    }
    ok()
}

#[inline(always)]
pub fn op_jumpdest(_pc: &mut u64, _evm: &mut Evm, _scope: &mut ScopeContext<'_>) -> OpResult {
    ok()
}

pub fn op_pc(pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    scope.stack.push(U256::from(*pc));
    ok()
}

pub fn op_msize(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let n = scope.memory.len() as u64;
    scope.stack.push(U256::from(n));
    ok()
}

pub fn op_gas(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let g = scope.contract.gas;
    scope.stack.push(U256::from(g));
    ok()
}

pub fn op_create(_pc: &mut u64, evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let value = scope.stack.pop();
    let offset = scope.stack.pop();
    let size = scope.stack.pop();
    let input = scope.memory.get_copy(low_u64(&offset), low_u64(&size));
    let mut gas = scope.contract.gas;
    if evm.chain_rules.is_eip150 {
        gas -= gas / 64;
    }
    scope.contract.use_gas(gas);
    let (res, addr, return_gas, suberr) = evm.create(&*scope.contract, input, gas, &value);
    // Push item on the stack based on the returned error. If the ruleset is
    // homestead we must check for CodeStoreOutOfGasError (homestead only
    // rule) and treat as an error, if the ruleset is frontier we must
    // ignore this error and pretend the operation was successful.
    let stackvalue = if evm.chain_rules.is_homestead && suberr == Some(VmError::CodeStoreOutOfGas) {
        U256::ZERO
    } else if suberr.is_some() && suberr != Some(VmError::CodeStoreOutOfGas) {
        U256::ZERO
    } else {
        from_address(&addr)
    };
    scope.stack.push(stackvalue);
    scope.contract.gas += return_gas;

    if suberr == Some(VmError::ExecutionReverted) {
        evm.op_ret = res;
        return Ok(());
    }
    ok()
}

pub fn op_create2(_pc: &mut u64, evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let endowment = scope.stack.pop();
    let offset = scope.stack.pop();
    let size = scope.stack.pop();
    let salt = scope.stack.pop();
    let input = scope.memory.get_copy(low_u64(&offset), low_u64(&size));
    let mut gas = scope.contract.gas;

    // Apply EIP150
    gas -= gas / 64;
    scope.contract.use_gas(gas);
    let (res, addr, return_gas, suberr) = evm.create2(&*scope.contract, input, gas, &endowment, &salt);
    // Push item on the stack based on the returned error.
    let stackvalue = if suberr.is_some() { U256::ZERO } else { from_address(&addr) };
    scope.stack.push(stackvalue);
    scope.contract.gas += return_gas;

    if suberr == Some(VmError::ExecutionReverted) {
        evm.op_ret = res;
        return Ok(());
    }
    ok()
}

#[inline]
fn finish_call(evm: &mut Evm, scope: &mut ScopeContext<'_>, ret_offset: &U256, ret_size: &U256, ret: Vec<u8>, return_gas: u64, err: Option<VmError>) -> OpResult {
    let temp = if err.is_some() { U256::ZERO } else { U256::from(1u8) };
    scope.stack.push(temp);
    if err.is_none() || err == Some(VmError::ExecutionReverted) {
        scope.memory.set(low_u64(ret_offset), low_u64(ret_size), &ret);
    }
    scope.contract.gas += return_gas;

    evm.op_ret = ret;
    Ok(())
}

pub fn op_call(_pc: &mut u64, evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    // Pop gas. The actual gas in interpreter.evm.callGasTemp.
    scope.stack.pop();
    let mut gas = evm.call_gas_temp;
    // Pop other call parameters.
    let addr = scope.stack.pop();
    let value = scope.stack.pop();
    let in_offset = scope.stack.pop();
    let in_size = scope.stack.pop();
    let ret_offset = scope.stack.pop();
    let ret_size = scope.stack.pop();
    let to_addr = to_address(&addr);
    // Get the arguments from the memory.
    let args = scope.memory.get_ptr(low_u64(&in_offset), low_u64(&in_size));

    if !value.is_zero() {
        gas += CALL_STIPEND;
    }

    let (ret, return_gas, err) = evm.call(&*scope.contract, to_addr, args, gas, &value);
    finish_call(evm, scope, &ret_offset, &ret_size, ret, return_gas, err)
}

pub fn op_call_code(_pc: &mut u64, evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    // Pop gas. The actual gas is in interpreter.evm.callGasTemp.
    scope.stack.pop();
    let mut gas = evm.call_gas_temp;
    // Pop other call parameters.
    let addr = scope.stack.pop();
    let value = scope.stack.pop();
    let in_offset = scope.stack.pop();
    let in_size = scope.stack.pop();
    let ret_offset = scope.stack.pop();
    let ret_size = scope.stack.pop();
    let to_addr = to_address(&addr);
    // Get arguments from the memory.
    let args = scope.memory.get_ptr(low_u64(&in_offset), low_u64(&in_size));

    if !value.is_zero() {
        gas += CALL_STIPEND;
    }

    let (ret, return_gas, err) = evm.call_code(&*scope.contract, to_addr, args, gas, &value);
    finish_call(evm, scope, &ret_offset, &ret_size, ret, return_gas, err)
}

pub fn op_delegate_call(_pc: &mut u64, evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    // Pop gas. The actual gas is in interpreter.evm.callGasTemp.
    scope.stack.pop();
    let gas = evm.call_gas_temp;
    // Pop other call parameters.
    let addr = scope.stack.pop();
    let in_offset = scope.stack.pop();
    let in_size = scope.stack.pop();
    let ret_offset = scope.stack.pop();
    let ret_size = scope.stack.pop();
    let to_addr = to_address(&addr);
    // Get arguments from the memory.
    let args = scope.memory.get_ptr(low_u64(&in_offset), low_u64(&in_size));

    let (ret, return_gas, err) = evm.delegate_call(&*scope.contract, to_addr, args, gas);
    finish_call(evm, scope, &ret_offset, &ret_size, ret, return_gas, err)
}

pub fn op_static_call(_pc: &mut u64, evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    // Pop gas. The actual gas is in interpreter.evm.callGasTemp.
    scope.stack.pop();
    let gas = evm.call_gas_temp;
    // Pop other call parameters.
    let addr = scope.stack.pop();
    let in_offset = scope.stack.pop();
    let in_size = scope.stack.pop();
    let ret_offset = scope.stack.pop();
    let ret_size = scope.stack.pop();
    let to_addr = to_address(&addr);
    // Get arguments from the memory.
    let args = scope.memory.get_ptr(low_u64(&in_offset), low_u64(&in_size));

    let (ret, return_gas, err) = evm.static_call(&*scope.contract, to_addr, args, gas);
    finish_call(evm, scope, &ret_offset, &ret_size, ret, return_gas, err)
}

pub fn op_return(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let offset = scope.stack.pop();
    let size = scope.stack.pop();
    _evm.op_ret = scope.memory.get_ptr(low_u64(&offset), low_u64(&size)).to_vec();
    Ok(())
}

pub fn op_revert(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let offset = scope.stack.pop();
    let size = scope.stack.pop();
    _evm.op_ret = scope.memory.get_ptr(low_u64(&offset), low_u64(&size)).to_vec();
    Ok(())
}

pub fn op_stop(_pc: &mut u64, _evm: &mut Evm, _scope: &mut ScopeContext<'_>) -> OpResult {
    ok()
}

pub fn op_suicide(_pc: &mut u64, evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let beneficiary = scope.stack.pop();
    // Quorum: get public/private state db based on addr
    let caddr = scope.contract.address();
    let db = evm.get_dual_state(&caddr);
    let balance = db.get_balance(&caddr);
    db.add_balance(&to_address(&beneficiary), &balance);
    db.suicide(&caddr);
    ok()
}

// following functions are used by the instruction jump  table

/// make log instruction function
pub fn op_log<const SIZE: usize>(_pc: &mut u64, evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let mut topics = Vec::with_capacity(SIZE);
    let m_start = scope.stack.pop();
    let m_size = scope.stack.pop();
    for _ in 0..SIZE {
        let addr = scope.stack.pop();
        topics.push(to_hash(&addr));
    }

    let d = scope.memory.get_copy(low_u64(&m_start), low_u64(&m_size));
    evm.state_db.add_log(Log {
        address: scope.contract.address(),
        topics,
        data: d,
        // This is a non-consensus field, but assigned here because
        // core/state doesn't know the current block number.
        block_number: low_u64(&evm.context.block_number),
        ..Default::default()
    });

    ok()
}

/// opPush1 is a specialized version of pushN
#[inline(always)]
pub fn op_push1(pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let code_len = scope.contract.code.len() as u64;
    *pc += 1;
    if *pc < code_len {
        let v = scope.contract.code[*pc as usize];
        scope.stack.push(U256::from(v));
    } else {
        scope.stack.push(U256::ZERO);
    }
    ok()
}

/// make push instruction function (`PUSHN`)
pub fn op_push<const N: usize>(pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let code = &scope.contract.code;
    let code_len = code.len();

    let start_min = code_len.min((*pc + 1) as usize);
    let end_min = code_len.min(start_min + N);

    let mut word = [0u8; 32];
    // right padded to N bytes, then SetBytes (big-endian)
    let avail = &code[start_min..end_min];
    let mut buf = [0u8; 32];
    buf[..avail.len()].copy_from_slice(avail);
    word[32 - N..].copy_from_slice(&buf[..N]);
    scope.stack.push(U256::from_be_bytes(word));

    *pc += N as u64;
    ok()
}

/// make dup instruction function
#[inline(always)]
pub fn op_dup<const N: usize>(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    scope.stack.dup(N);
    ok()
}

/// make swap instruction function (swaps the top with the N+1'th item)
#[inline(always)]
pub fn op_swap<const N: usize>(_pc: &mut u64, _evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    // switch n + 1 otherwise n would be swapped with n
    scope.stack.swap(N + 1);
    ok()
}

// ---------------------------------------------------------------- EIP opcodes (eips.go)

pub fn op_self_balance(_pc: &mut u64, evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let balance = evm.state_db.get_balance(&scope.contract.address());
    scope.stack.push(balance);
    ok()
}

/// opChainID implements CHAINID opcode
pub fn op_chain_id(_pc: &mut u64, evm: &mut Evm, scope: &mut ScopeContext<'_>) -> OpResult {
    let chain_id = evm.chain_config().chain_id.unwrap_or(U256::ZERO);
    scope.stack.push(chain_id);
    ok()
}

#[allow(dead_code)]
fn _unused(_: Address) {}
