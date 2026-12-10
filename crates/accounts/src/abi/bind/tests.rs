//! Ports of `bind_quorum_test.go`, `base_test.go` and `util_test.go`. The Go tests that need
//! `backends.SimulatedBackend` (util_test.go) use a scripted `DeployBackend` instead, see the
//! crate notes: there is no simulated chain in the Rust port.

use super::*;
use quorum_types::Signer as _;
use crate::abi::{Abi, Value};
use crate::ethereum::CallMsg;
use num_bigint::BigInt;
use quorum_common::{keccak256, Address, EncryptedPayloadHash, Hash, U256};
use quorum_rpc::Context;
use quorum_types::{Log, Receipt, Transaction};
use std::sync::{Arc, Mutex};

// ---------------------------------------------------------------------------------------
// bind_quorum_test.go
// ---------------------------------------------------------------------------------------

fn hash512(s: &str) -> EncryptedPayloadHash {
    // Go `crypto.Keccak512`
    EncryptedPayloadHash::from_bytes(&quorum_crypto::keccak512(&[s.as_bytes()]))
}

#[derive(Default)]
struct MockTransactor {
    captured_tx: Mutex<Option<Transaction>>,
    captured_args: Mutex<Option<PrivateTxArgs>>,
}

impl ContractTransactor for MockTransactor {
    fn prepare_private_transaction(&self, _: &[u8], _: &str) -> Result<EncryptedPayloadHash, BindError> {
        Ok(hash512("encrypted-private-payload"))
    }
    fn distribute_transaction(&self, _: &Context, tx: &Transaction, args: &PrivateTxArgs) -> Result<String, BindError> {
        *self.captured_tx.lock().unwrap() = Some(tx.clone());
        *self.captured_args.lock().unwrap() = Some(args.clone());
        Ok(hash512("encrypted-private-tx").hex())
    }
    fn send_transaction(&self, _: &Context, _: &Transaction, _: &PrivateTxArgs) -> Result<(), BindError> {
        Ok(())
    }
    fn pending_code_at(&self, _: &Context, _: &Address) -> Result<Vec<u8>, BindError> {
        panic!("implement me")
    }
    fn pending_nonce_at(&self, _: &Context, _: &Address) -> Result<u64, BindError> {
        panic!("implement me")
    }
    fn suggest_gas_price(&self, _: &Context) -> Result<U256, BindError> {
        panic!("implement me")
    }
    fn estimate_gas(&self, _: &Context, _: &CallMsg) -> Result<u64, BindError> {
        panic!("implement me")
    }
}

fn passthrough_signer() -> SignerFn {
    Arc::new(|_, tx| Ok(tx.clone()))
}

fn private_opts(precompile: bool) -> TransactOpts {
    TransactOpts {
        nonce: Some(U256::from(1u64)),
        private_for: Some(vec!["tm1".to_string()]),
        is_using_privacy_precompile: precompile,
        // arbitrary values to skip the logic we're not testing
        gas_price: Some(U256::ZERO),
        gas_limit: 1,
        signer: Some(passthrough_signer()),
        ..Default::default()
    }
}

fn contract_addr() -> Address {
    Address::from_hex("0x1932c48b2bf8102ba33b4a6b545c32236e342f34")
}

/// Go `TestBoundContract_Transact_ContractCreation_PrivateTransaction`.
#[test]
fn transact_contract_creation_private_transaction() {
    let transactor = Arc::new(MockTransactor::default());
    let c = BoundContract::new(Address::default(), Abi::default(), None, Some(transactor), None);
    let mut opts = private_opts(false);
    let tx = c.transact(&mut opts, None, vec![]).unwrap();
    assert_eq!(tx.nonce(), 1);
    assert_eq!(tx.to(), None);
    assert_eq!(tx.data(), hash512("encrypted-private-payload").bytes());
    assert!(tx.is_private());
}

/// Go `TestBoundContract_Transact_ContractCreation_PrivacyPrecompile`.
#[test]
fn transact_contract_creation_privacy_precompile() {
    let transactor = Arc::new(MockTransactor::default());
    let c = BoundContract::new(Address::default(), Abi::default(), None, Some(transactor.clone()), None);
    let mut opts = private_opts(true);
    let pmt = c.transact(&mut opts, None, vec![]).unwrap();

    // the privacy marker transaction
    assert_eq!(pmt.nonce(), 1);
    assert_eq!(pmt.to(), Some(quorum_common::quorum::quorum_privacy_precompile_contract_address()));
    assert_eq!(pmt.data(), hash512("encrypted-private-tx").bytes());
    assert!(!pmt.is_private());
    // Go clears PrivateFor on the caller's opts
    assert_eq!(opts.private_for, None);

    // the captured internal private transaction
    let pvt = transactor.captured_tx.lock().unwrap().clone().unwrap();
    assert_eq!(pvt.nonce(), 1);
    assert_eq!(pvt.to(), None);
    assert_eq!(pvt.data(), hash512("encrypted-private-payload").bytes());
    assert!(pvt.is_private());
    assert_eq!(transactor.captured_args.lock().unwrap().clone().unwrap().private_for, Some(vec!["tm1".to_string()]));
}

/// Go `TestBoundContract_Transact_Transaction_PrivateTransaction`.
#[test]
fn transact_transaction_private_transaction() {
    let transactor = Arc::new(MockTransactor::default());
    let addr = contract_addr();
    let c = BoundContract::new(addr, Abi::default(), None, Some(transactor), None);
    let mut opts = private_opts(false);
    let tx = c.transact(&mut opts, Some(&addr), vec![]).unwrap();
    assert_eq!(tx.nonce(), 1);
    assert_eq!(tx.to(), Some(addr));
    assert_eq!(tx.data(), hash512("encrypted-private-payload").bytes());
    assert!(tx.is_private());
}

/// Go `TestBoundContract_Transact_Transaction_PrivacyPrecompile`.
#[test]
fn transact_transaction_privacy_precompile() {
    let transactor = Arc::new(MockTransactor::default());
    let addr = contract_addr();
    let c = BoundContract::new(addr, Abi::default(), None, Some(transactor.clone()), None);
    let mut opts = private_opts(true);
    let pmt = c.transact(&mut opts, Some(&addr), vec![]).unwrap();
    assert_eq!(pmt.nonce(), 1);
    assert_eq!(pmt.to(), Some(quorum_common::quorum::quorum_privacy_precompile_contract_address()));
    assert_eq!(pmt.data(), hash512("encrypted-private-tx").bytes());
    assert!(!pmt.is_private());

    let pvt = transactor.captured_tx.lock().unwrap().clone().unwrap();
    assert_eq!(pvt.nonce(), 1);
    assert_eq!(pvt.to(), Some(addr));
    assert_eq!(pvt.data(), hash512("encrypted-private-payload").bytes());
    assert!(pvt.is_private());
    assert_eq!(transactor.captured_args.lock().unwrap().clone().unwrap().private_for, Some(vec!["tm1".to_string()]));
}

// ---------------------------------------------------------------------------------------
// base_test.go
// ---------------------------------------------------------------------------------------

#[derive(Default)]
struct MockCaller {
    code_at_block_number: Mutex<Option<Option<U256>>>,
    call_contract_block_number: Mutex<Option<Option<U256>>>,
    pending_code_at_called: Mutex<bool>,
    pending_call_contract_called: Mutex<bool>,
}

impl ContractCaller for MockCaller {
    fn code_at(&self, _: &Context, _: &Address, bn: Option<&U256>) -> Result<Vec<u8>, BindError> {
        *self.code_at_block_number.lock().unwrap() = Some(bn.copied());
        Ok(vec![1, 2, 3])
    }
    fn call_contract(&self, _: &Context, _: &CallMsg, bn: Option<&U256>) -> Result<Vec<u8>, BindError> {
        *self.call_contract_block_number.lock().unwrap() = Some(bn.copied());
        Ok(vec![])
    }
    fn as_pending(&self) -> Option<&dyn PendingContractCaller> {
        Some(self)
    }
}

impl PendingContractCaller for MockCaller {
    fn pending_code_at(&self, _: &Context, _: &Address) -> Result<Vec<u8>, BindError> {
        *self.pending_code_at_called.lock().unwrap() = true;
        Ok(vec![])
    }
    fn pending_call_contract(&self, _: &Context, _: &CallMsg) -> Result<Vec<u8>, BindError> {
        *self.pending_call_contract_called.lock().unwrap() = true;
        Ok(vec![])
    }
}

/// Go `TestPassingBlockNumber`.
#[test]
fn passing_block_number() {
    let mc = Arc::new(MockCaller::default());
    let abi = Abi::from_json(br#"[{"type":"function","name":"something","inputs":[],"outputs":[]}]"#).unwrap();
    let bc = BoundContract::new(Address::default(), abi, Some(mc.clone()), None, None);
    let block_number = U256::from(42u64);

    let _ = bc.call(Some(&CallOpts { block_number: Some(block_number), ..Default::default() }), "something", &[]);
    assert_eq!(*mc.call_contract_block_number.lock().unwrap(), Some(Some(block_number)), "CallContract() was not passed the block number");
    assert_eq!(*mc.code_at_block_number.lock().unwrap(), Some(Some(block_number)), "CodeAt() was not passed the block number");

    let _ = bc.call(Some(&CallOpts::default()), "something", &[]);
    assert_eq!(*mc.call_contract_block_number.lock().unwrap(), Some(None), "CallContract() was passed a block number when it should not have been");
    assert_eq!(*mc.code_at_block_number.lock().unwrap(), Some(None), "CodeAt() was passed a block number when it should not have been");

    let _ = bc.call(Some(&CallOpts { block_number: Some(block_number), pending: true, ..Default::default() }), "something", &[]);
    assert!(*mc.pending_call_contract_called.lock().unwrap());
    assert!(*mc.pending_code_at_called.lock().unwrap());
}

const HEX_DATA: &str = "0x000000000000000000000000376c47978271565f56deb45495afa69e59c16ab200000000000000000000000000000000000000000000000000000000000000010000000000000000000000000000000000000000000000000000000000000060000000000000000000000000000000000000000000000000000000000000000158";

fn new_mock_log(topics: Vec<Hash>, tx_hash: Hash) -> Log {
    Log {
        address: Address::default(),
        topics,
        data: quorum_common::bytes::from_hex(HEX_DATA),
        block_number: 26,
        tx_hash,
        tx_index: 111,
        block_hash: Hash::from_slice(&[1, 2, 3, 4, 5]),
        index: 7,
        removed: false,
        ..Default::default()
    }
}

fn received_abi(indexed_name: &str, indexed_type: &str) -> Abi {
    Abi::from_json(
        format!(
            r#"[{{"anonymous":false,"inputs":[{{"indexed":true,"name":"{indexed_name}","type":"{indexed_type}"}},{{"indexed":false,"name":"sender","type":"address"}},{{"indexed":false,"name":"amount","type":"uint256"}},{{"indexed":false,"name":"memo","type":"bytes"}}],"name":"received","type":"event"}}]"#
        )
        .as_bytes(),
    )
    .unwrap()
}

fn unpack_and_check(key: &str, indexed_value: Value, abi: Abi, mock_log: Log) {
    let bc = BoundContract::new(Address::default(), abi, None, None, None);
    let mut received = std::collections::BTreeMap::new();
    bc.unpack_log_into_map(&mut received, "received", &mock_log).unwrap();
    let mut expected = std::collections::BTreeMap::new();
    expected.insert(key.to_string(), indexed_value);
    expected.insert("sender".to_string(), Value::Address(Address::from_hex("0x376c47978271565f56DEB45495afa69E59c16Ab2")));
    expected.insert("amount".to_string(), Value::Uint(BigInt::from(1)));
    expected.insert("memo".to_string(), Value::Bytes(vec![88]));
    assert_eq!(received, expected);
}

/// Go `TestUnpackIndexedStringTyLogIntoMap`.
#[test]
fn unpack_indexed_string_ty_log_into_map() {
    let hash = keccak256(b"testName");
    let log = new_mock_log(vec![Hash::default(), hash], Hash::default());
    unpack_and_check("name", Value::Hash(hash), received_abi("name", "string"), log);
}

/// Go `TestUnpackIndexedSliceTyLogIntoMap`.
#[test]
fn unpack_indexed_slice_ty_log_into_map() {
    let slice_bytes = quorum_rlp::encode(&quorum_rlp::Value::List(
        ["name1", "name2", "name3", "name4"].iter().map(|s| quorum_rlp::Value::Bytes(s.as_bytes().to_vec())).collect(),
    ));
    let hash = keccak256(&slice_bytes);
    let log = new_mock_log(vec![Hash::default(), hash], Hash::default());
    unpack_and_check("names", Value::Hash(hash), received_abi("names", "string[]"), log);
}

/// Go `TestUnpackIndexedArrayTyLogIntoMap`.
#[test]
fn unpack_indexed_array_ty_log_into_map() {
    let arr = [Address::default(), Address::from_hex("0x376c47978271565f56DEB45495afa69E59c16Ab2")];
    let arr_bytes = quorum_rlp::encode(&quorum_rlp::Value::List(arr.iter().map(|a| quorum_rlp::Value::Bytes(a.0.to_vec())).collect()));
    let hash = keccak256(&arr_bytes);
    let log = new_mock_log(vec![Hash::default(), hash], Hash::default());
    unpack_and_check("addresses", Value::Hash(hash), received_abi("addresses", "address[2]"), log);
}

/// Go `TestUnpackIndexedFuncTyLogIntoMap`.
#[test]
fn unpack_indexed_func_ty_log_into_map() {
    let mock_address = Address::from_hex("0x376c47978271565f56DEB45495afa69E59c16Ab2");
    let hash = keccak256(b"mockFunction(address,uint)");
    let mut function_ty_bytes = mock_address.0.to_vec();
    function_ty_bytes.extend_from_slice(&hash.0[..4]);
    let mut function_ty = [0u8; 24];
    function_ty.copy_from_slice(&function_ty_bytes[0..24]);
    let log = new_mock_log(
        vec![Hash::from_hex("0x99b5620489b6ef926d4518936cfec15d305452712b88bd59da2d9c10fb0953e8"), Hash::from_slice(&function_ty_bytes)],
        Hash::from_hex("0x5c698f13940a2153440c6d19660878bc90219d9298fdcf37365aa8d88d40fc42"),
    );
    unpack_and_check("function", Value::Function(function_ty), received_abi("function", "function"), log);
}

/// Go `TestUnpackIndexedBytesTyLogIntoMap`.
#[test]
fn unpack_indexed_bytes_ty_log_into_map() {
    let hash = keccak256(&[1, 2, 3, 4, 5]);
    let log = new_mock_log(
        vec![Hash::from_hex("0x99b5620489b6ef926d4518936cfec15d305452712b88bd59da2d9c10fb0953e8"), hash],
        Hash::from_hex("0x5c698f13940a2153440c6d19660878bc90219d9298fdcf37365aa8d88d40fc42"),
    );
    unpack_and_check("content", Value::Hash(hash), received_abi("content", "bytes"), log);
}

// ---------------------------------------------------------------------------------------
// util_test.go (scripted backend instead of SimulatedBackend)
// ---------------------------------------------------------------------------------------

struct ScriptedBackend {
    /// receipts by tx hash once "mined"
    receipts: Mutex<std::collections::HashMap<Hash, Receipt>>,
    code: Vec<u8>,
}

impl DeployBackend for ScriptedBackend {
    fn transaction_receipt(&self, _: &Context, h: &Hash) -> Result<Option<Receipt>, BindError> {
        Ok(self.receipts.lock().unwrap().get(h).cloned())
    }
    fn code_at(&self, _: &Context, _: &Address, _: Option<&U256>) -> Result<Vec<u8>, BindError> {
        Ok(self.code.clone())
    }
}

fn deploy_tx(nonce: u64) -> Transaction {
    Transaction::new_contract_creation(nonce, U256::ZERO, 3_000_000, U256::from(1u64), quorum_common::bytes::from_hex("6060604052600a8060106000396000f360606040526008565b00"))
}

fn mined(tx: &Transaction, addr: Address) -> Receipt {
    Receipt { contract_address: addr, tx_hash: tx.hash(), ..Default::default() }
}

/// Go `TestWaitDeployed` ("successful deploy" and "empty code").
#[test]
fn wait_deployed_success_and_empty_code() {
    let want = Address::from_hex("0x3a220f351252089d385b29beca14e27f204c296a");
    // the contract address Go derives from (testKey address, nonce 0)
    let key = quorum_crypto::hex_to_ecdsa("b71c71a67e1177ad4e901695e1b4b9ee17ae16c6668d313eac2f96dbcda3f291").unwrap();
    let sender = quorum_crypto::pubkey_to_address(&key.public_key());
    assert_eq!(quorum_crypto::create_address(sender, 0), want);

    for (code, err) in [(vec![0x60u8], None), (vec![], Some(BindError(ERR_NO_CODE_AFTER_DEPLOY.into())))] {
        let tx = deploy_tx(0);
        let backend = ScriptedBackend { receipts: Mutex::new(Default::default()), code };
        let ctx = Context::background();
        // "wait for it to get mined in the background": the receipt appears after the first poll
        backend.receipts.lock().unwrap().insert(tx.hash(), mined(&tx, want));
        let got = wait_deployed_every(&ctx, &backend, &tx, std::time::Duration::from_millis(10));
        match err {
            None => assert_eq!(got.unwrap(), want),
            Some(e) => assert_eq!(got.unwrap_err(), DeployError { address: want, error: e }),
        }
    }
}

/// Go `TestWaitDeployedCornerCases`.
#[test]
fn wait_deployed_corner_cases() {
    let backend = ScriptedBackend { receipts: Mutex::new(Default::default()), code: vec![] };
    let (ctx, cancel) = Context::background().with_cancel();
    // a transaction to an account
    let tx = Transaction::new_transaction(0, Address::from_hex("0x01"), U256::ZERO, 3_000_000, U256::from(1u64), vec![]);
    let e = wait_deployed_every(&ctx, &backend, &tx, std::time::Duration::from_millis(10)).unwrap_err();
    assert_eq!(e.to_string(), "tx is not contract creation");

    // a transaction that is not mined: canceling the context ends the wait
    let tx = deploy_tx(1);
    let backend = Arc::new(backend);
    let b2 = backend.clone();
    let ctx2 = ctx.clone();
    let h = std::thread::spawn(move || wait_deployed_every(&ctx2, b2.as_ref(), &tx, std::time::Duration::from_millis(10)));
    std::thread::sleep(std::time::Duration::from_millis(50));
    cancel.cancel();
    assert_eq!(h.join().unwrap().unwrap_err().to_string(), "context canceled");
}

/// A zero contract address in the receipt is an error (Go "zero address").
#[test]
fn wait_deployed_zero_address() {
    let tx = deploy_tx(0);
    let backend = ScriptedBackend { receipts: Mutex::new(Default::default()), code: vec![1] };
    backend.receipts.lock().unwrap().insert(tx.hash(), mined(&tx, Address::default()));
    let e = wait_deployed_every(&Context::background(), &backend, &tx, std::time::Duration::from_millis(10)).unwrap_err();
    assert_eq!(e.to_string(), "zero address");
}

// ---------------------------------------------------------------------------------------
// auth.go / base.go behaviour without Go tests
// ---------------------------------------------------------------------------------------

fn test_key() -> quorum_crypto::PrivateKey {
    quorum_crypto::hex_to_ecdsa("b71c71a67e1177ad4e901695e1b4b9ee17ae16c6668d313eac2f96dbcda3f291").unwrap()
}

#[test]
fn keyed_transactor_with_chain_id() {
    let key = test_key();
    let sender = quorum_crypto::pubkey_to_address(&key.public_key());
    assert_eq!(new_keyed_transactor_with_chain_id(key.clone(), None).err().unwrap().to_string(), ERR_NO_CHAIN_ID);
    let opts = new_keyed_transactor_with_chain_id(key, Some(&U256::from(1337u64))).unwrap();
    assert_eq!(opts.from, sender);
    let signer = opts.signer.clone().unwrap();
    let tx = Transaction::new_transaction(0, Address::from_hex("0x01"), U256::ZERO, 21000, U256::from(1u64), vec![]);
    let signed = signer(sender, &tx).unwrap();
    let s = quorum_types::latest_signer_for_chain_id(Some(U256::from(1337u64)));
    assert_eq!(s.sender(&signed).unwrap(), sender);
    assert_eq!(signer(Address::default(), &tx).unwrap_err().to_string(), ERR_NOT_AUTHORIZED);
    // private transactions use the Quorum private signer
    let mut ptx = tx.clone();
    ptx.set_private();
    let signed = signer(sender, &ptx).unwrap();
    assert!(signed.is_private());
    assert_eq!(quorum_types::QuorumPrivateTxSigner.sender(&signed).unwrap(), sender);
}

struct LogBackend(Vec<Log>);

impl ContractFilterer for LogBackend {
    fn filter_logs(&self, _: &Context, q: &crate::ethereum::FilterQuery) -> Result<Vec<Log>, BindError> {
        assert_eq!(q.from_block, Some(U256::from(5u64)));
        assert_eq!(q.to_block, Some(U256::from(9u64)));
        assert_eq!(q.topics.len(), 1);
        Ok(self.0.clone())
    }
    fn subscribe_filter_logs(&self, _: &Context, _: &crate::ethereum::FilterQuery, _: std::sync::mpsc::SyncSender<Log>) -> Result<Arc<dyn crate::event::Subscription>, BindError> {
        Err(BindError::new("unsupported"))
    }
}

#[test]
fn filter_logs_streams_buffered_logs() {
    let abi = received_abi("name", "string");
    let logs: Vec<Log> = (0..300u64).map(|i| Log { block_number: i, ..Default::default() }).collect();
    let bc = BoundContract::new(Address::default(), abi, None, None, Some(Arc::new(LogBackend(logs))));
    let (rx, sub) = bc.filter_logs(Some(&FilterOpts { start: 5, end: Some(9), context: None }), "received", &[]).unwrap();
    // more logs than the 128 deep channel: the producer waits for the consumer
    for i in 0..300u64 {
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap().block_number, i);
    }
    sub.unsubscribe();
}
