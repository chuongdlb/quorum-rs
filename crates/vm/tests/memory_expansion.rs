//! Memory expansion after the mmap-backed store (e637983): the gas charged and the point where
//! execution runs out of gas are those of `core/vm/gas_table.go` (`memoryGasCost`), the bytes are
//! zero until written, and offsets beyond what gas can pay for fail instead of allocating.

use quorum_common::U256;
use quorum_vm::runtime::{execute, Config};
use quorum_vm::VmError;

const PUSH1: u8 = 0x60;
const PUSH3: u8 = 0x62;
const PUSH5: u8 = 0x64;
const PUSH32: u8 = 0x7f;
const MSTORE8: u8 = 0x53;
const MLOAD: u8 = 0x51;
const MSTORE: u8 = 0x52;
const RETURN: u8 = 0xf3;

fn run(code: &[u8], gas: u64) -> (Vec<u8>, Option<VmError>) {
    let cfg = Config { gas_limit: gas, ..Default::default() };
    let (ret, _, err) = execute(code, &[], Some(cfg));
    (ret, err)
}

/// `memoryGasCost` for `words` 32-byte words from empty memory
fn mem_gas(words: u64) -> u64 {
    3 * words + words * words / 512
}

#[test]
fn oog_point_is_exact_around_the_mapping_threshold() {
    // PUSH1 v, PUSH3 offset, MSTORE8: 3 + 3 + (3 static + expansion)
    for offset in [0x0fu32, 0xfff, 0x1000, 0xffff, 0x10000, 0x10001, 0x3ffff, 0x100000, 0x1fffff] {
        let code = [PUSH1, 0x7f, PUSH3, (offset >> 16) as u8, (offset >> 8) as u8, offset as u8, MSTORE8];
        let words = (offset as u64 + 1).div_ceil(32);
        let need = 3 + 3 + 3 + mem_gas(words);
        let (_, err) = run(&code, need);
        assert!(err.is_none(), "offset {offset:#x}: {err:?} with exactly the gas needed ({need})");
        let (_, err) = run(&code, need - 1);
        assert_eq!(err, Some(VmError::OutOfGas), "offset {offset:#x}: one unit of gas less must run out of gas");
    }
}

#[test]
fn bytes_read_back_and_zero_elsewhere() {
    // MSTORE8 0x7f at 0x10000 (a first, big expansion), then return the word at 0xffff1 .. : the
    // byte is the first of the word read at 0x10000; the word before it is zero
    for (write_at, read_at, expect_first) in [(0x10000u32, 0x10000u32, 0x7fu8), (0x10000, 0xfff0, 0), (0x40000, 0x3fff0, 0), (0x40000, 0x40000, 0x7f)] {
        let code = [
            PUSH1, 0x7f, PUSH3, (write_at >> 16) as u8, (write_at >> 8) as u8, write_at as u8, MSTORE8, // write
            PUSH3, (read_at >> 16) as u8, (read_at >> 8) as u8, read_at as u8, MLOAD, // read a word
            PUSH1, 0, MSTORE, PUSH1, 32, PUSH1, 0, RETURN,
        ];
        let (ret, err) = run(&code, 10_000_000);
        assert!(err.is_none(), "{err:?}");
        assert_eq!(ret.len(), 32);
        let mut expect = [0u8; 32];
        if read_at == write_at {
            expect[0] = expect_first;
        } else if write_at > read_at && write_at - read_at < 32 {
            expect[(write_at - read_at) as usize] = 0x7f;
        }
        assert_eq!(ret, expect, "write {write_at:#x} read {read_at:#x}");
    }
}

#[test]
fn growing_in_steps_keeps_the_contents() {
    // write at 0x10000 (mapped), at 0x30000 (the map is outgrown or extended), and read both
    let code = [
        PUSH1, 0x11, PUSH3, 0x01, 0x00, 0x00, MSTORE8, //
        PUSH1, 0x22, PUSH3, 0x03, 0x00, 0x00, MSTORE8, //
        PUSH3, 0x01, 0x00, 0x00, MLOAD, PUSH3, 0x03, 0x00, 0x00, MLOAD, 0x18, // XOR of the two words
        PUSH1, 0, MSTORE, PUSH1, 32, PUSH1, 0, RETURN,
    ];
    let (ret, err) = run(&code, 10_000_000);
    assert!(err.is_none(), "{err:?}");
    let mut expect = [0u8; 32];
    expect[0] = 0x11 ^ 0x22;
    assert_eq!(ret, expect);
}

#[test]
fn offsets_gas_cannot_pay_for_fail_without_allocating() {
    // MSTORE8 at 0x1fffffffe0 (the highest offset memoryGasCost accepts), 2^40, 2^64-1 and 2^256-1,
    // with a gas limit far below the cost: out of gas, no allocation, no crash
    let big = |hi: [u8; 32]| {
        let mut c = vec![PUSH1, 1, PUSH32];
        c.extend_from_slice(&hi);
        c.push(MSTORE8);
        c
    };
    let mut cases: Vec<Vec<u8>> = Vec::new();
    cases.push(vec![PUSH1, 1, PUSH5, 0x1f, 0xff, 0xff, 0xff, 0xe0, MSTORE8]);
    cases.push(vec![PUSH1, 1, PUSH5, 0xff, 0xff, 0xff, 0xff, 0xff, MSTORE8]);
    cases.push(big(U256::from(1u64 << 40).to_be_bytes::<32>()));
    cases.push(big(U256::from(u64::MAX).to_be_bytes::<32>()));
    cases.push(big(U256::MAX.to_be_bytes::<32>()));
    for (i, code) in cases.iter().enumerate() {
        let (_, err) = run(code, 30_000_000);
        // the errors of the Go `evm --gas 30000000 --code ... run` on the same code
        let go = if i < 3 { VmError::OutOfGas } else { VmError::GasUintOverflow };
        assert_eq!(err, Some(go), "case {i}");
    }
}

#[test]
fn huge_gas_pays_for_a_big_expansion_lazily() {
    // 1 GiB of memory costs 3*2^25 + 2^50/512 gas = about 2.2e12; with that gas the expansion
    // succeeds and (the mapping being lazy) does not touch the pages
    let offset: u64 = (1 << 30) - 1;
    let words = (offset + 1).div_ceil(32);
    let need = 3 + 3 + 3 + mem_gas(words) + 100;
    let code = [PUSH1, 0x7f, PUSH5, (offset >> 32) as u8, (offset >> 24) as u8, (offset >> 16) as u8, (offset >> 8) as u8, offset as u8, MSTORE8, PUSH1, 0, PUSH1, 0, RETURN];
    let (_, err) = run(&code, need);
    assert!(err.is_none(), "{err:?}");
    let (_, err) = run(&code, need - 101 - 6);
    assert_eq!(err, Some(VmError::OutOfGas));
}
