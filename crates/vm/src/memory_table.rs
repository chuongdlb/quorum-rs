//! Port of `core/vm/memory_table.go`.

use crate::common::{calc_mem_size64, calc_mem_size64_with_uint};
use crate::stack::Stack;

pub fn memory_sha3(stack: &Stack) -> (u64, bool) {
    calc_mem_size64(stack.back(0), stack.back(1))
}

pub fn memory_call_data_copy(stack: &Stack) -> (u64, bool) {
    calc_mem_size64(stack.back(0), stack.back(2))
}

pub fn memory_return_data_copy(stack: &Stack) -> (u64, bool) {
    calc_mem_size64(stack.back(0), stack.back(2))
}

pub fn memory_code_copy(stack: &Stack) -> (u64, bool) {
    calc_mem_size64(stack.back(0), stack.back(2))
}

pub fn memory_ext_code_copy(stack: &Stack) -> (u64, bool) {
    calc_mem_size64(stack.back(1), stack.back(3))
}

pub fn memory_mload(stack: &Stack) -> (u64, bool) {
    calc_mem_size64_with_uint(stack.back(0), 32)
}

pub fn memory_mstore8(stack: &Stack) -> (u64, bool) {
    calc_mem_size64_with_uint(stack.back(0), 1)
}

pub fn memory_mstore(stack: &Stack) -> (u64, bool) {
    calc_mem_size64_with_uint(stack.back(0), 32)
}

pub fn memory_create(stack: &Stack) -> (u64, bool) {
    calc_mem_size64(stack.back(1), stack.back(2))
}

pub fn memory_create2(stack: &Stack) -> (u64, bool) {
    calc_mem_size64(stack.back(1), stack.back(2))
}

pub fn memory_call(stack: &Stack) -> (u64, bool) {
    let (x, overflow) = calc_mem_size64(stack.back(5), stack.back(6));
    if overflow {
        return (0, true);
    }
    let (y, overflow) = calc_mem_size64(stack.back(3), stack.back(4));
    if overflow {
        return (0, true);
    }
    if x > y {
        return (x, false);
    }
    (y, false)
}

pub fn memory_delegate_call(stack: &Stack) -> (u64, bool) {
    let (x, overflow) = calc_mem_size64(stack.back(4), stack.back(5));
    if overflow {
        return (0, true);
    }
    let (y, overflow) = calc_mem_size64(stack.back(2), stack.back(3));
    if overflow {
        return (0, true);
    }
    if x > y {
        return (x, false);
    }
    (y, false)
}

pub fn memory_static_call(stack: &Stack) -> (u64, bool) {
    let (x, overflow) = calc_mem_size64(stack.back(4), stack.back(5));
    if overflow {
        return (0, true);
    }
    let (y, overflow) = calc_mem_size64(stack.back(2), stack.back(3));
    if overflow {
        return (0, true);
    }
    if x > y {
        return (x, false);
    }
    (y, false)
}

pub fn memory_return(stack: &Stack) -> (u64, bool) {
    calc_mem_size64(stack.back(0), stack.back(1))
}

pub fn memory_revert(stack: &Stack) -> (u64, bool) {
    calc_mem_size64(stack.back(0), stack.back(1))
}

pub fn memory_log(stack: &Stack) -> (u64, bool) {
    calc_mem_size64(stack.back(0), stack.back(1))
}
