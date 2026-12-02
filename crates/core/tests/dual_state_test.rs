//! Ports of `core/dual_state_test.go` and `core/private_state_test.go`.

use quorum_common::bytes::hex2bytes;
use quorum_common::{Address, Hash, U256};
use quorum_core::call_helper::CallHelper;
use quorum_core::evm::{new_evm_block_context, new_evm_tx_context};
use quorum_params::ChainConfig;
use quorum_state::{StateDatabase, StateDb};
use quorum_types::{Header, Message};
use quorum_vm::contract::AccountRef;
use quorum_vm::evm::{Evm, StateHandle};
use quorum_vm::interpreter::Config as VmConfig;
use std::rc::Rc;
use std::sync::Arc;

fn addr(b: u8) -> Address {
    let mut a = [0u8; 20];
    a[0] = b;
    Address(a)
}

fn hash_b(b: u8) -> Hash {
    let mut h = [0u8; 32];
    h[0] = b;
    Hash(h)
}

fn dual_state_test_header() -> Header {
    Header { number: U256::ZERO, time: 43, difficulty: U256::from(1000488u64), gas_limit: 4700000, ..Default::default() }
}

fn new_state(db: &Arc<StateDatabase>) -> Rc<StateDb> {
    Rc::new(StateDb::new(Hash::ZERO, db.clone()).unwrap())
}

fn new_db() -> Arc<StateDatabase> {
    StateDatabase::new(quorum_ethdb::rawdb::new_memory_database())
}

/// `callmsg{addr: author, to: &to, value: 1, gas: 1000000, gasPrice: 0}`
fn callmsg(author: Address, to: Address) -> Message {
    Message::new(author, Some(to), 0, U256::from(1u8), 1000000, U256::ZERO, Vec::new(), Default::default(), true)
}

fn env(msg: &Message, public: &Rc<StateDb>, private: &Rc<StateDb>, config: ChainConfig) -> Evm {
    let author = Address::ZERO;
    let ctx = new_evm_block_context(&dual_state_test_header(), None, Some(&author));
    let tx_ctx = new_evm_tx_context(msg);
    let p: StateHandle = public.clone();
    let q: StateHandle = private.clone();
    Evm::new(ctx, tx_ctx, p, q, Arc::new(config), VmConfig::default())
}

const CALLER_SSTORE_CALLEE_RESULT: &str = "60016000600060006000730200000000000000000000000000000000000000620186a0f160005160005500";

#[test]
fn dual_state_private_to_public_call() {
    let call_addr = addr(1);
    let db = new_db();
    let public_state = new_state(&db);
    public_state.set_code(&addr(2), hex2bytes("600a6000526001601ff300"));
    let private_state = new_state(&db);
    private_state.set_code(&call_addr, hex2bytes(CALLER_SSTORE_CALLEE_RESULT));

    let msg = callmsg(Address::ZERO, call_addr);
    let mut e = env(&msg, &public_state, &private_state, ChainConfig::default());
    let _ = e.call(&AccountRef(Address::ZERO), call_addr, msg.data(), msg.gas(), &U256::ZERO);

    let value = private_state.get_state(&call_addr, &Hash::ZERO);
    assert_eq!(value, hash_b(10), "expected 10 got {}", hex::encode(value.0));
}

#[test]
fn dual_state_public_to_private_call() {
    let call_addr = addr(1);
    let db = new_db();
    let private_state = new_state(&db);
    private_state.set_code(&addr(2), hex2bytes("600a6000526001601ff300"));
    let public_state = new_state(&db);
    public_state.set_code(&call_addr, hex2bytes(CALLER_SSTORE_CALLEE_RESULT));

    let msg = callmsg(Address::ZERO, call_addr);
    // Go passes publicState twice here
    let mut e = env(&msg, &public_state, &public_state, ChainConfig::default());
    let _ = e.call(&AccountRef(Address::ZERO), call_addr, msg.data(), msg.gas(), &U256::ZERO);

    let value = public_state.get_state(&call_addr, &Hash::ZERO);
    assert_eq!(value, Hash::ZERO, "expected 0 got {}", hex::encode(value.0));
}

#[test]
fn dual_state_read_only() {
    let call_addr = addr(1);
    let db = new_db();
    let public_state = new_state(&db);
    public_state.set_code(&addr(2), hex2bytes("600a60005500"));
    let private_state = new_state(&db);
    private_state.set_code(&call_addr, hex2bytes(CALLER_SSTORE_CALLEE_RESULT));

    let msg = callmsg(Address::ZERO, call_addr);
    let mut e = env(&msg, &public_state, &private_state, ChainConfig::default());
    let _ = e.call(&AccountRef(Address::ZERO), call_addr, msg.data(), msg.gas(), &U256::ZERO);

    let value = public_state.get_state(&addr(2), &Hash::ZERO);
    assert_eq!(value, Hash::ZERO, "expected 0 got {}", hex::encode(value.0));
}

const CALLEE_CONTRACT_CODE: &str = "600a6000526001601ff300"; // a function that returns 10
/// a function that calls the callee's function at its address and returns the same value
const CALLER_CONTRACT_CODE: &str = "6001600060006000730200000000000000000000000000000000000000620186a0fa60016000f300";

fn verify_static_call(private_state: &Rc<StateDb>, public_state: &Rc<StateDb>, expected: Hash) {
    let author = Address::ZERO;
    let caller = addr(1);
    let msg = callmsg(author, caller);
    let config = ChainConfig { byzantium_block: Some(U256::ZERO), ..Default::default() };
    let mut e = env(&msg, public_state, private_state, config);
    let (ret, _, err) = e.call(&AccountRef(author), caller, msg.data(), msg.gas(), &U256::ZERO);
    assert!(err.is_none(), "Call error: {:?}", err);
    let value = hash_b(ret[0]);
    assert_eq!(value, expected, "expected {} got {}", hex::encode(expected.0), hex::encode(value.0));
}

#[test]
fn static_call_when_public_to_public() {
    let db = new_db();
    let public_state = new_state(&db);
    public_state.set_code(&addr(1), hex2bytes(CALLER_CONTRACT_CODE));
    public_state.set_code(&addr(2), hex2bytes(CALLEE_CONTRACT_CODE));
    verify_static_call(&public_state, &public_state, hash_b(10));
}

#[test]
fn static_call_when_public_to_private_in_the_party() {
    let db = new_db();
    let private_state = new_state(&db);
    private_state.set_code(&addr(2), hex2bytes(CALLEE_CONTRACT_CODE));
    let public_state = new_state(&db);
    public_state.set_code(&addr(1), hex2bytes(CALLER_CONTRACT_CODE));
    verify_static_call(&private_state, &public_state, hash_b(10));
}

#[test]
fn static_call_when_public_to_private_not_in_the_party() {
    let db = new_db();
    let private_state = new_state(&db);
    let public_state = new_state(&db);
    public_state.set_code(&addr(1), hex2bytes(CALLER_CONTRACT_CODE));
    verify_static_call(&private_state, &public_state, Hash::ZERO);
}

#[test]
fn static_call_when_private_to_public() {
    let db = new_db();
    let private_state = new_state(&db);
    private_state.set_code(&addr(1), hex2bytes(CALLER_CONTRACT_CODE));
    let public_state = new_state(&db);
    public_state.set_code(&addr(2), hex2bytes(CALLEE_CONTRACT_CODE));
    verify_static_call(&private_state, &public_state, hash_b(10));
}

fn big(n: u8) -> Hash {
    // `Hash.Big()` comparison in private_state_test.go: the numeric value n
    let mut h = [0u8; 32];
    h[31] = n;
    Hash(h)
}

// ---------------------------------------------------------------------------- private_state_test.go

/// `ExampleMakeCallHelper`
#[test]
fn example_make_call_helper() {
    let key = quorum_crypto::generate_key();
    let mut helper = CallHelper::new();
    // Private contract address
    let prv = addr(1);
    helper.private_state.set_code(&prv, hex2bytes("600a60005500"));
    // Public contract address
    let pubc = addr(2);
    helper.public_state.set_code(&pubc, hex2bytes("601460005500"));

    helper.make_call(true, &key, prv, &[]).unwrap();
    helper.make_call(false, &key, pubc, &[]).unwrap();

    // Output: Private: 10 / Public: 20
    assert_eq!(helper.private_state.get_state(&prv, &Hash::ZERO), big(10));
    assert_eq!(helper.public_state.get_state(&pubc, &Hash::ZERO), big(20));
}

/// Store then log
#[test]
fn private_transaction() {
    let key = quorum_crypto::generate_key();
    let mut helper = CallHelper::new();
    let private_state = helper.private_state.clone();
    let public_state = helper.public_state.clone();

    let prv = addr(1);
    let pubc = addr(2);
    // SSTORE(0, 10): 600a600055 + LOG1 01, 00, 00: 600060006001a1
    private_state.set_code(&prv, hex2bytes("600a600055600060006001a1"));
    // SSTORE(0, 14): 6014600055
    public_state.set_code(&pubc, hex2bytes("6014600055"));

    assert!(!public_state.exist(&prv), "didn't expect private contract address to exist on public state");

    // Private transaction 1
    helper.make_call(true, &key, prv, &[]).unwrap();
    assert_eq!(private_state.get_state(&prv, &Hash::ZERO), big(10), "expected state to have 10");
    assert_eq!(private_state.logs().len(), 1, "expected private state to have 1 log");
    assert_eq!(public_state.logs().len(), 0, "expected public state to have 0 logs");
    assert!(!public_state.exist(&prv), "didn't expect private contract address to exist on public state");
    assert!(private_state.exist(&prv), "expected private contract address to exist on private state");

    // Public transaction 1
    helper.make_call(false, &key, pubc, &[]).unwrap();
    assert_eq!(public_state.get_state(&pubc, &Hash::ZERO), big(20), "expected state to have 20");

    // Private transaction 2
    let _ = helper.make_call(true, &key, prv, &[]);
    assert_eq!(private_state.get_state(&prv, &Hash::ZERO), big(10), "expected state to have 10");

    assert!(!public_state.exist(&prv), "didn't expect private contract address to exist on public state");
    assert!(!private_state.exist(&pubc), "didn't expect public contract address to exist on private state");
}
