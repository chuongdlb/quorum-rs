//! Port of `core/vm/instructions_test.go`, `analysis_test.go`, `gas_table_test.go`,
//! `evm_test.go` and `logger_test.go`.

use quorum_common::{Address, Hash, U256};
use quorum_params::{Rules, ALL_ETHASH_PROTOCOL_CHANGES, TEST_CHAIN_CONFIG};
use quorum_vm::analysis::code_bitmap;
use quorum_vm::contract::{AccountRef, Contract};
use quorum_vm::contracts::active_precompiles;
use quorum_vm::errors::VmError;
use quorum_vm::evm::{BlockContext, Evm, TxContext};
use quorum_vm::gas_table::memory_gas_cost;
use quorum_vm::instructions::*;
use quorum_vm::interpreter::{Config, ScopeContext};
use quorum_vm::jump_table::ExecutionFunc;
use quorum_vm::logger::{StructLogger, Tracer};
use quorum_vm::memory::Memory;
use quorum_vm::memstate::MemoryStateDB;
use quorum_vm::opcodes::OpCode;
use quorum_vm::stack::Stack;
use std::rc::Rc;
use std::sync::Arc;

fn hex2bytes(s: &str) -> Vec<u8> {
    hex::decode(s).unwrap()
}

fn u256_hex(s: &str) -> U256 {
    U256::from_be_slice(&hex2bytes(s))
}

fn new_test_env() -> Evm {
    let state = Rc::new(MemoryStateDB::new());
    let ctx = BlockContext {
        can_transfer: Arc::new(|_, _, _| true),
        transfer: Arc::new(|_, _, _, _| {}),
        get_hash: Arc::new(|_| Hash::ZERO),
        coinbase: Address::ZERO,
        gas_limit: 0,
        block_number: U256::ZERO,
        time: U256::ZERO,
        difficulty: U256::ZERO,
    };
    Evm::new(ctx, TxContext::default(), state.clone(), state, Arc::new(TEST_CHAIN_CONFIG.clone()), Config::default())
}

fn new_contract(evm: &Evm) -> Contract {
    let c = AccountRef(Address::ZERO);
    Contract::new(&c, Address::ZERO, U256::ZERO, 0, &evm.jumpdests)
}

struct Case {
    x: String,
    y: String,
    expected: String,
}

fn test_two_operand_op(cases: &[Case], op: ExecutionFunc, name: &str) {
    let mut env = new_test_env();
    let mut contract = new_contract(&env);
    let mut pc = 0u64;
    let mut scope = ScopeContext { memory: Memory::new(), stack: Stack::new(), contract: &mut contract };
    for (i, t) in cases.iter().enumerate() {
        let x = u256_hex(&t.x);
        let y = u256_hex(&t.y);
        let expected = u256_hex(&t.expected);
        scope.stack.push(x);
        scope.stack.push(y);
        op(&mut pc, &mut env, &mut scope).unwrap();
        assert_eq!(scope.stack.len(), 1, "Expected one item on stack after {}", name);
        let actual = scope.stack.pop();
        assert_eq!(actual, expected, "Testcase {} {}, {}({:x}, {:x})", name, i, name, x, y);
    }
}

fn c(x: &str, y: &str, e: &str) -> Case {
    Case { x: x.into(), y: y.into(), expected: e.into() }
}

#[test]
fn test_byte_op() {
    let tests = vec![
        c("ABCDEF0908070605040302010000000000000000000000000000000000000000", "00", "AB"),
        c("ABCDEF0908070605040302010000000000000000000000000000000000000000", "01", "CD"),
        c("00CDEF090807060504030201ffffffffffffffffffffffffffffffffffffffff", "00", "00"),
        c("00CDEF090807060504030201ffffffffffffffffffffffffffffffffffffffff", "01", "CD"),
        c("0000000000000000000000000000000000000000000000000000000000102030", "1F", "30"),
        c("0000000000000000000000000000000000000000000000000000000000102030", "1E", "20"),
        c("ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff", "20", "00"),
        c("ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff", "FFFFFFFFFFFFFFFF", "00"),
    ];
    test_two_operand_op(&tests, op_byte, "byte");
}

const Z: &str = "0000000000000000000000000000000000000000000000000000000000000000";
const ONE: &str = "0000000000000000000000000000000000000000000000000000000000000001";
const F: &str = "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";

#[test]
fn test_shl() {
    let tests = vec![
        c(ONE, "01", "0000000000000000000000000000000000000000000000000000000000000002"),
        c(ONE, "ff", "8000000000000000000000000000000000000000000000000000000000000000"),
        c(ONE, "0100", Z),
        c(ONE, "0101", Z),
        c(F, "00", F),
        c(F, "01", "fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffe"),
        c(F, "ff", "8000000000000000000000000000000000000000000000000000000000000000"),
        c(F, "0100", Z),
        c(Z, "01", Z),
        c("7fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff", "01", "fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffe"),
    ];
    test_two_operand_op(&tests, op_shl, "shl");
}

#[test]
fn test_shr() {
    let m = "8000000000000000000000000000000000000000000000000000000000000000";
    let tests = vec![
        c(ONE, "00", ONE),
        c(ONE, "01", Z),
        c(m, "01", "4000000000000000000000000000000000000000000000000000000000000000"),
        c(m, "ff", ONE),
        c(m, "0100", Z),
        c(m, "0101", Z),
        c(F, "00", F),
        c(F, "01", "7fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"),
        c(F, "ff", ONE),
        c(F, "0100", Z),
        c(Z, "01", Z),
    ];
    test_two_operand_op(&tests, op_shr, "shr");
}

#[test]
fn test_sar() {
    let m = "8000000000000000000000000000000000000000000000000000000000000000";
    let s = "7fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";
    let tests = vec![
        c(ONE, "00", ONE),
        c(ONE, "01", Z),
        c(m, "01", "c000000000000000000000000000000000000000000000000000000000000000"),
        c(m, "ff", F),
        c(m, "0100", F),
        c(m, "0101", F),
        c(F, "00", F),
        c(F, "01", F),
        c(F, "ff", F),
        c(F, "0100", F),
        c(Z, "01", Z),
        c("4000000000000000000000000000000000000000000000000000000000000000", "fe", ONE),
        c(s, "f8", "000000000000000000000000000000000000000000000000000000000000007f"),
        c(s, "fe", ONE),
        c(s, "ff", Z),
        c(s, "0100", Z),
    ];
    test_two_operand_op(&tests, op_sar, "sar");
}

#[test]
fn test_add_mod() {
    let mut env = new_test_env();
    let mut contract = new_contract(&env);
    let mut pc = 0u64;
    let mut scope = ScopeContext { memory: Memory::new(), stack: Stack::new(), contract: &mut contract };
    let tests = [(
        F,
        "fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffe",
        F,
        "fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffe",
    )];
    for (i, (x, y, z, expected)) in tests.iter().enumerate() {
        scope.stack.push(u256_hex(z));
        scope.stack.push(u256_hex(y));
        scope.stack.push(u256_hex(x));
        op_addmod(&mut pc, &mut env, &mut scope).unwrap();
        let actual = scope.stack.pop();
        assert_eq!(actual, u256_hex(expected), "Testcase {}", i);
    }
}

fn two_op_methods() -> Vec<(&'static str, ExecutionFunc)> {
    vec![
        ("add", op_add as ExecutionFunc),
        ("sub", op_sub),
        ("mul", op_mul),
        ("div", op_div),
        ("sdiv", op_sdiv),
        ("mod", op_mod),
        ("smod", op_smod),
        ("exp", op_exp),
        ("signext", op_sign_extend),
        ("lt", op_lt),
        ("gt", op_gt),
        ("slt", op_slt),
        ("sgt", op_sgt),
        ("eq", op_eq),
        ("and", op_and),
        ("or", op_or),
        ("xor", op_xor),
        ("byte", op_byte),
        ("shl", op_shl),
        ("shr", op_shr),
        ("sar", op_sar),
    ]
}

#[test]
fn test_json_testcases() {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Tc {
        x: String,
        y: String,
        expected: String,
    }
    let mut total = 0;
    for (name, f) in two_op_methods() {
        let path = format!("{}/tests/data/testcases/testcases_{}.json", env!("CARGO_MANIFEST_DIR"), name);
        let data = std::fs::read(&path).unwrap_or_else(|e| panic!("Failed to read file {}: {}", path, e));
        let tcs: Vec<Tc> = serde_json::from_slice(&data).unwrap();
        total += tcs.len();
        let cases: Vec<Case> = tcs.into_iter().map(|t| Case { x: t.x, y: t.y, expected: t.expected }).collect();
        test_two_operand_op(&cases, f, name);
    }
    assert_eq!(total, 21 * 81);
}

#[test]
fn test_op_mstore() {
    let mut env = new_test_env();
    let mut contract = new_contract(&env);
    let mut mem = Memory::new();
    mem.resize(64);
    let mut pc = 0u64;
    let v = "abcdef00000000000000abba000000000deaf000000c0de00100000000133700";
    let mut scope = ScopeContext { memory: mem, stack: Stack::new(), contract: &mut contract };
    scope.stack.push(u256_hex(v));
    scope.stack.push(U256::ZERO);
    op_mstore(&mut pc, &mut env, &mut scope).unwrap();
    assert_eq!(hex::encode(scope.memory.get_copy(0, 32)), v, "Mstore fail");
    scope.stack.push(U256::from(1u8));
    scope.stack.push(U256::ZERO);
    op_mstore(&mut pc, &mut env, &mut scope).unwrap();
    assert_eq!(
        hex::encode(scope.memory.get_copy(0, 32)),
        "0000000000000000000000000000000000000000000000000000000000000001",
        "Mstore failed to overwrite previous value"
    );
}

fn from_hex(s: &str) -> Vec<u8> {
    let s = s.strip_prefix("0x").unwrap_or(s);
    // common.FromHex pads odd-length input with a leading zero
    if s.len() % 2 == 1 {
        hex::decode(format!("0{}", s)).unwrap()
    } else {
        hex::decode(s).unwrap()
    }
}

fn bytes_to_address(b: &[u8]) -> Address {
    let mut a = [0u8; 20];
    let n = b.len().min(20);
    a[20 - n..].copy_from_slice(&b[b.len() - n..]);
    Address(a)
}

fn bytes_to_hash(b: &[u8]) -> Hash {
    let mut a = [0u8; 32];
    let n = b.len().min(32);
    a[32 - n..].copy_from_slice(&b[b.len() - n..]);
    Hash(a)
}

#[test]
fn test_create2_addresses() {
    let tests = [
        ("0x0000000000000000000000000000000000000000", "0x0000000000000000000000000000000000000000", "0x00", "0x4d1a2e2bb4f88f0250f26ffff098b0b30b26bf38"),
        ("0xdeadbeef00000000000000000000000000000000", "0x0000000000000000000000000000000000000000", "0x00", "0xB928f69Bb1D91Cd65274e3c79d8986362984fDA3"),
        ("0xdeadbeef00000000000000000000000000000000", "0xfeed000000000000000000000000000000000000", "0x00", "0xD04116cDd17beBE565EB2422F2497E06cC1C9833"),
        ("0x0000000000000000000000000000000000000000", "0x0000000000000000000000000000000000000000", "0xdeadbeef", "0x70f2b2914A2a4b783FaEFb75f459A580616Fcb5e"),
        ("0x00000000000000000000000000000000deadbeef", "0xcafebabe", "0xdeadbeef", "0x60f3f640a8508fC6a86d45DF051962668E1e8AC7"),
        ("0x00000000000000000000000000000000deadbeef", "0xcafebabe", "0xdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef", "0x1d8bfDC5D46DC4f61D6b6115972536eBE6A8854C"),
        ("0x0000000000000000000000000000000000000000", "0x0000000000000000000000000000000000000000", "0x", "0xE33C0C7F7df4809055C3ebA6c09CFe4BaF1BD9e0"),
    ];
    for (i, (origin, salt, code, expected)) in tests.iter().enumerate() {
        let origin = bytes_to_address(&from_hex(origin));
        let salt = bytes_to_hash(&from_hex(salt));
        let code_hash = quorum_common::keccak256(&from_hex(code));
        let address = quorum_vm::evm::create_address2(&origin, &salt.0, &code_hash.0);
        let expected = bytes_to_address(&from_hex(expected));
        assert_eq!(expected, address, "test {}", i);
    }
}

#[test]
fn test_jump_dest_analysis() {
    const PUSH1: u8 = 0x60;
    const PUSH2: u8 = 0x61;
    const PUSH3: u8 = 0x62;
    const PUSH8: u8 = 0x67;
    const PUSH16: u8 = 0x6f;
    const PUSH32: u8 = 0x7f;
    let tests: Vec<(Vec<u8>, u8, usize)> = vec![
        (vec![PUSH1, 0x01, 0x01, 0x01], 0x40, 0),
        (vec![PUSH1, PUSH1, PUSH1, PUSH1], 0x50, 0),
        (vec![PUSH8, PUSH8, PUSH8, PUSH8, PUSH8, PUSH8, PUSH8, PUSH8, 0x01, 0x01, 0x01], 0x7F, 0),
        (vec![PUSH8, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01], 0x80, 1),
        (vec![0x01, 0x01, 0x01, 0x01, 0x01, PUSH2, PUSH2, PUSH2, 0x01, 0x01, 0x01], 0x03, 0),
        (vec![0x01, 0x01, 0x01, 0x01, 0x01, PUSH2, 0x01, 0x01, 0x01, 0x01, 0x01], 0x00, 1),
        (vec![PUSH3, 0x01, 0x01, 0x01, PUSH1, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01], 0x74, 0),
        (vec![PUSH3, 0x01, 0x01, 0x01, PUSH1, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01], 0x00, 1),
        (vec![0x01, PUSH8, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01], 0x3F, 0),
        (vec![0x01, PUSH8, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01], 0xC0, 1),
        (vec![PUSH16, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01], 0x7F, 0),
        (vec![PUSH16, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01], 0xFF, 1),
        (vec![PUSH16, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01], 0x80, 2),
        (vec![PUSH8, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, PUSH1, 0x01], 0x7f, 0),
        (vec![PUSH8, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, PUSH1, 0x01], 0xA0, 1),
        (vec![PUSH32], 0x7F, 0),
        (vec![PUSH32], 0xFF, 1),
        (vec![PUSH32], 0xFF, 2),
    ];
    for (code, exp, which) in tests {
        let ret = code_bitmap(&code);
        assert_eq!(ret[which], exp, "expected {:x}, got {:02x}", exp, ret[which]);
    }
}

#[test]
fn test_memory_gas_cost() {
    let tests: [(u64, u64, bool); 2] = [(0x1fffffffe0, 36028809887088637, false), (0x1fffffffe1, 0, true)];
    for (i, (size, cost, overflow)) in tests.iter().enumerate() {
        let r = memory_gas_cost(&mut Memory::new(), *size);
        let (v, is_overflow) = match r {
            Ok(v) => (v, false),
            Err(VmError::GasUintOverflow) => (0, true),
            Err(e) => panic!("test {}: unexpected error {}", i, e),
        };
        assert_eq!(is_overflow, *overflow, "test {}: overflow mismatch", i);
        assert_eq!(v, *cost, "test {}: gas cost mismatch", i);
    }
}

#[test]
fn test_eip2200() {
    // (original, gaspool, input, used, refund, failure)
    let tests: Vec<(u8, u64, &str, u64, u64, Option<VmError>)> = vec![
        (0, u64::MAX, "0x60006000556000600055", 1612, 0, None),
        (0, u64::MAX, "0x60006000556001600055", 20812, 0, None),
        (0, u64::MAX, "0x60016000556000600055", 20812, 19200, None),
        (0, u64::MAX, "0x60016000556002600055", 20812, 0, None),
        (0, u64::MAX, "0x60016000556001600055", 20812, 0, None),
        (1, u64::MAX, "0x60006000556000600055", 5812, 15000, None),
        (1, u64::MAX, "0x60006000556001600055", 5812, 4200, None),
        (1, u64::MAX, "0x60006000556002600055", 5812, 0, None),
        (1, u64::MAX, "0x60026000556000600055", 5812, 15000, None),
        (1, u64::MAX, "0x60026000556003600055", 5812, 0, None),
        (1, u64::MAX, "0x60026000556001600055", 5812, 4200, None),
        (1, u64::MAX, "0x60026000556002600055", 5812, 0, None),
        (1, u64::MAX, "0x60016000556000600055", 5812, 15000, None),
        (1, u64::MAX, "0x60016000556002600055", 5812, 0, None),
        (1, u64::MAX, "0x60016000556001600055", 1612, 0, None),
        (0, u64::MAX, "0x600160005560006000556001600055", 40818, 19200, None),
        (1, u64::MAX, "0x600060005560016000556000600055", 10818, 19200, None),
        (1, 2306, "0x6001600055", 2306, 0, Some(VmError::OutOfGas)),
        (1, 2307, "0x6001600055", 806, 0, None),
    ];
    for (i, (original, gaspool, input, used, refund, failure)) in tests.into_iter().enumerate() {
        use quorum_vm::interface::{MinimalApiState, StateDB};
        let address = bytes_to_address(b"contract");
        let statedb = Rc::new(MemoryStateDB::new());
        statedb.create_account(&address);
        statedb.set_code(&address, from_hex(input));
        statedb.set_state(&address, &Hash::ZERO, &bytes_to_hash(&[original]));
        statedb.finalise(true); // Push the state into the "original" slot

        let ctx = BlockContext {
            can_transfer: Arc::new(|_, _, _| true),
            transfer: Arc::new(|_, _, _, _| {}),
            get_hash: Arc::new(|_| Hash::ZERO),
            coinbase: Address::ZERO,
            gas_limit: 0,
            block_number: U256::ZERO,
            time: U256::ZERO,
            difficulty: U256::ZERO,
        };
        let cfg = Config { extra_eips: vec![2200], ..Default::default() };
        let mut vmenv = Evm::new(ctx, TxContext::default(), statedb.clone(), statedb.clone(), Arc::new(ALL_ETHASH_PROTOCOL_CHANGES.clone()), cfg);

        let (_, gas, err) = vmenv.call(&AccountRef(Address::ZERO), address, &[], gaspool, &U256::ZERO);
        assert_eq!(err, failure, "test {}: failure mismatch", i);
        assert_eq!(gaspool - gas, used, "test {}: gas used mismatch", i);
        assert_eq!(vmenv.state_db.get_refund(), refund, "test {}: gas refund mismatch", i);
    }
}

#[test]
fn test_active_precompiles() {
    fn a(n: u8) -> Address {
        let mut b = [0u8; 20];
        b[19] = n;
        Address(b)
    }
    let privacy = quorum_vm::ext::quorum_common_privacy_precompile_address();
    let cases: Vec<(&str, Rules, Vec<Address>)> = vec![
        (
            "istanbul-plus-quorum-privacy",
            Rules { is_istanbul: true, is_privacy_precompile: true, ..Default::default() },
            vec![a(1), a(2), a(3), a(4), a(5), a(6), a(7), a(8), a(9), privacy],
        ),
        (
            "homestead-plus-quorum-privacy",
            Rules { is_homestead: true, is_privacy_precompile: true, ..Default::default() },
            vec![a(1), a(2), a(3), a(4), privacy],
        ),
        (
            "istanbul",
            Rules { is_istanbul: true, is_privacy_precompile: false, ..Default::default() },
            vec![a(1), a(2), a(3), a(4), a(5), a(6), a(7), a(8), a(9)],
        ),
        ("homestead", Rules { is_homestead: true, ..Default::default() }, vec![a(1), a(2), a(3), a(4)]),
    ];
    for (name, rules, want) in cases {
        let mut got = active_precompiles(&rules);
        let mut want = want;
        got.sort();
        want.sort();
        assert_eq!(want, got, "{}", name);
    }
}

#[test]
fn test_store_capture() {
    let env = new_test_env();
    let mut logger = StructLogger::new(None);
    let mut contract = new_contract(&env);
    let addr = contract.address();
    let mut scope = ScopeContext { memory: Memory::new(), stack: Stack::new(), contract: &mut contract };
    scope.stack.push(U256::from(1u8));
    scope.stack.push(U256::ZERO);
    logger.capture_state(&env, 0, OpCode::SSTORE, 0, 0, &scope, &[], 0, None);
    let st = logger.storage_of(&addr).expect("no storage");
    assert!(!st.is_empty(), "expected exactly 1 changed value on address {:x?}, got {}", addr, st.len());
    let exp = bytes_to_hash(&[1]);
    assert_eq!(st[&Hash::ZERO], exp);
}
