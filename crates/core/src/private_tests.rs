//! Ports of `core/dual_state_test.go` and `core/private_state_test.go`.

use crate::call_helper::CallHelper;
use crate::evm::{can_transfer, new_evm_block_context, new_evm_tx_context, transfer as do_transfer};
use quorum_common::{Address, Hash, U256};
use quorum_crypto::generate_key;
use quorum_params::ChainConfig;
use quorum_state::{StateDatabase, StateDb};
use quorum_types::{AccessList, Header, Message};
use quorum_vm::contract::AccountRef;
use quorum_vm::evm::{Evm, StateHandle};
use quorum_vm::Config as VmConfig;
use std::rc::Rc;
use std::sync::Arc;

fn hex(s: &str) -> Vec<u8> {
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect()
}

fn addr(b: u8) -> Address {
    let mut a = [0u8; 20];
    a[0] = b;
    Address(a)
}

fn hash_with_first(b: u8) -> Hash {
    let mut h = [0u8; 32];
    h[0] = b;
    Hash(h)
}

/// `dualStateTestHeader`
fn dual_state_test_header() -> Header {
    Header { number: U256::ZERO, time: 43, difficulty: U256::from(1000488u64), gas_limit: 4700000, ..Default::default() }
}

/// Two states over the same disk database (`state.New(common.Hash{}, state.NewDatabase(db), nil)`
/// twice).
fn new_state(db: &Arc<dyn quorum_ethdb::Database>) -> Rc<StateDb> {
    Rc::new(StateDb::new(Hash::ZERO, StateDatabase::new(db.clone())).unwrap())
}

/// `callmsg{addr: author, to: &callAddr, value: 1, gas: 1000000, gasPrice: 0, data: nil}`
fn call_msg(to: Address) -> Message {
    Message::new(Address::ZERO, Some(to), 0, U256::from(1u64), 1000000, U256::ZERO, Vec::new(), AccessList::default(), true)
}

fn new_evm(public: &Rc<StateDb>, private: &Rc<StateDb>, config: ChainConfig, msg: &Message) -> Evm {
    let author = Address::ZERO;
    let mut ctx = new_evm_block_context(&dual_state_test_header(), None, Some(&author));
    ctx.can_transfer = Arc::new(|db, a, v| can_transfer(db, a, v));
    ctx.transfer = Arc::new(|db, s, r, a| do_transfer(db, s, r, a));
    let tx_ctx = new_evm_tx_context(msg);
    let (p, q): (StateHandle, StateHandle) = (public.clone(), private.clone());
    Evm::new(ctx, tx_ctx, p, q, Arc::new(config), VmConfig::default())
}

const STORE_CALL_RESULT_CALLER: &str = "60016000600060006000730200000000000000000000000000000000000000620186a0f160005160005500";
const RETURNS_10: &str = "600a6000526001601ff300"; // a function that returns 10

#[test]
fn test_dual_state_private_to_public_call() {
    let call_addr = addr(1);

    let db = quorum_ethdb::rawdb::new_memory_database();
    let public_state = new_state(&db);
    public_state.set_code(&addr(2), hex(RETURNS_10));

    let private_state = new_state(&db);
    private_state.set_code(&call_addr, hex(STORE_CALL_RESULT_CALLER));

    let msg = call_msg(call_addr);
    let mut env = new_evm(&public_state, &private_state, ChainConfig::default(), &msg);
    env.call(&AccountRef(Address::ZERO), call_addr, msg.data(), msg.gas(), &U256::ZERO);

    let value = private_state.get_state(&call_addr, &Hash::ZERO);
    assert_eq!(value, hash_with_first(10), "expected 10 got {value:?}");
}

#[test]
fn test_dual_state_public_to_private_call() {
    let call_addr = addr(1);

    let db = quorum_ethdb::rawdb::new_memory_database();
    let private_state = new_state(&db);
    private_state.set_code(&addr(2), hex(RETURNS_10));

    let public_state = new_state(&db);
    public_state.set_code(&call_addr, hex(STORE_CALL_RESULT_CALLER));

    let msg = call_msg(call_addr);
    let mut env = new_evm(&public_state, &public_state, ChainConfig::default(), &msg);
    env.call(&AccountRef(Address::ZERO), call_addr, msg.data(), msg.gas(), &U256::ZERO);

    let value = public_state.get_state(&call_addr, &Hash::ZERO);
    assert_eq!(value, Hash::ZERO, "expected 0 got {value:?}");
}

#[test]
fn test_dual_state_read_only() {
    let call_addr = addr(1);

    let db = quorum_ethdb::rawdb::new_memory_database();
    let public_state = new_state(&db);
    public_state.set_code(&addr(2), hex("600a60005500"));

    let private_state = new_state(&db);
    private_state.set_code(&call_addr, hex(STORE_CALL_RESULT_CALLER));

    let msg = call_msg(call_addr);
    let mut env = new_evm(&public_state, &private_state, ChainConfig::default(), &msg);
    env.call(&AccountRef(Address::ZERO), call_addr, msg.data(), msg.gas(), &U256::ZERO);

    let value = public_state.get_state(&addr(2), &Hash::ZERO);
    assert_eq!(value, Hash::ZERO, "expected 0 got {value:?}");
}

const CALLEE_CONTRACT_CODE: &str = RETURNS_10;
// a function that calls the callee's function at its address and return the same value
//000000: PUSH1 0x01 / PUSH1 0x00 / PUSH1 0x00 / PUSH1 0x00 / PUSH20 0x0200..00 / PUSH3 0x0186a0 /
//STATICCALL / PUSH1 0x01 / PUSH1 0x00 / RETURN / STOP
const CALLER_CONTRACT_CODE: &str = "6001600060006000730200000000000000000000000000000000000000620186a0fa60016000f300";

fn verify_static_call(private_state: &Rc<StateDb>, public_state: &Rc<StateDb>, expected_hash: Hash) {
    let caller_address = addr(1);
    let msg = call_msg(caller_address);
    let config = ChainConfig { byzantium_block: Some(U256::ZERO), ..Default::default() };
    let mut env = new_evm(public_state, private_state, config, &msg);

    let (ret, _, err) = env.call(&AccountRef(Address::ZERO), caller_address, msg.data(), msg.gas(), &U256::ZERO);

    assert!(err.is_none(), "Call error: {err:?}");
    let value = hash_with_first(ret[0]);
    assert_eq!(value, expected_hash, "expected {expected_hash:?} got {value:?}");
}

#[test]
fn test_static_call_when_public_to_public() {
    let db = quorum_ethdb::rawdb::new_memory_database();

    let public_state = new_state(&db);
    public_state.set_code(&addr(1), hex(CALLER_CONTRACT_CODE));
    public_state.set_code(&addr(2), hex(CALLEE_CONTRACT_CODE));

    verify_static_call(&public_state, &public_state, hash_with_first(10));
}

#[test]
fn test_static_call_when_public_to_private_in_the_party() {
    let db = quorum_ethdb::rawdb::new_memory_database();

    let private_state = new_state(&db);
    private_state.set_code(&addr(2), hex(CALLEE_CONTRACT_CODE));

    let public_state = new_state(&db);
    public_state.set_code(&addr(1), hex(CALLER_CONTRACT_CODE));

    verify_static_call(&private_state, &public_state, hash_with_first(10));
}

#[test]
fn test_static_call_when_public_to_private_not_in_the_party() {
    let db = quorum_ethdb::rawdb::new_memory_database();

    let private_state = new_state(&db);

    let public_state = new_state(&db);
    public_state.set_code(&addr(1), hex(CALLER_CONTRACT_CODE));

    verify_static_call(&private_state, &public_state, Hash::ZERO);
}

#[test]
fn test_static_call_when_private_to_public() {
    let db = quorum_ethdb::rawdb::new_memory_database();

    let private_state = new_state(&db);
    private_state.set_code(&addr(1), hex(CALLER_CONTRACT_CODE));

    let public_state = new_state(&db);
    public_state.set_code(&addr(2), hex(CALLEE_CONTRACT_CODE));

    verify_static_call(&private_state, &public_state, hash_with_first(10));
}

// ------------------------------------------------------------------------- private_state_test.go

fn big(h: Hash) -> U256 {
    U256::from_be_bytes(h.0)
}

/// `ExampleMakeCallHelper` (its output is "Private: 10" and "Public: 20")
#[test]
fn example_make_call_helper() {
    let key = generate_key();
    let mut helper = CallHelper::new();
    // Private contract address
    let prv_contract_addr = addr(1);
    // Initialise custom code for private contract
    helper.private_state.set_code(&prv_contract_addr, hex("600a60005500"));
    // Public contract address
    let pub_contract_addr = addr(2);
    // Initialise custom code for public contract
    helper.public_state.set_code(&pub_contract_addr, hex("601460005500"));

    // Make a call to the private contract
    helper.make_call(true, &key, prv_contract_addr, &[]).unwrap();
    // Make a call to the public contract
    helper.make_call(false, &key, pub_contract_addr, &[]).unwrap();

    assert_eq!(big(helper.private_state.get_state(&prv_contract_addr, &Hash::ZERO)), U256::from(10u64), "Private");
    assert_eq!(big(helper.public_state.get_state(&pub_contract_addr, &Hash::ZERO)), U256::from(20u64), "Public");
}

// 600a600055600060006001a1: PUSH1 0x0a, PUSH1 0x00, SSTORE, PUSH1 0, PUSH1 0, PUSH1 1, LOG1
//
// Store then log
#[test]
fn test_private_transaction() {
    let key = generate_key();
    let mut helper = CallHelper::new();
    let private_state = helper.private_state.clone();
    let public_state = helper.public_state.clone();

    let prv_contract_addr = addr(1);
    let pub_contract_addr = addr(2);
    // SSTORE (K,V) SSTORE(0, 10): 600a600055
    // +
    // LOG1 OFFSET LEN TOPIC,  LOG1 (a1) 01, 00, 00: 600060006001a1
    private_state.set_code(&prv_contract_addr, hex("600a600055600060006001a1"));
    // SSTORE (K,V) SSTORE(0, 14): 6014600055
    public_state.set_code(&pub_contract_addr, hex("6014600055"));

    assert!(!public_state.exist(&prv_contract_addr), "didn't expect private contract address to exist on public state");

    // Private transaction 1
    helper.make_call(true, &key, prv_contract_addr, &[]).unwrap();
    let state_entry = big(private_state.get_state(&prv_contract_addr, &Hash::ZERO));
    assert_eq!(state_entry, U256::from(10u64), "expected state to have 10, got {state_entry}");
    assert_eq!(private_state.logs().len(), 1, "expected private state to have 1 log");
    assert_eq!(public_state.logs().len(), 0, "expected public state to have 0 logs");
    assert!(!public_state.exist(&prv_contract_addr), "didn't expect private contract address to exist on public state");
    assert!(private_state.exist(&prv_contract_addr), "expected private contract address to exist on private state");

    // Public transaction 1
    helper.make_call(false, &key, pub_contract_addr, &[]).unwrap();
    let state_entry = big(public_state.get_state(&pub_contract_addr, &Hash::ZERO));
    assert_eq!(state_entry, U256::from(20u64), "expected state to have 20, got {state_entry}");

    // Private transaction 2
    let _ = helper.make_call(true, &key, prv_contract_addr, &[]);
    let state_entry = big(private_state.get_state(&prv_contract_addr, &Hash::ZERO));
    assert_eq!(state_entry, U256::from(10u64), "expected state to have 10, got {state_entry}");

    assert!(!public_state.exist(&prv_contract_addr), "didn't expect private contract address to exist on public state");
    assert!(!private_state.exist(&pub_contract_addr), "didn't expect public contract address to exist on private state");
}
