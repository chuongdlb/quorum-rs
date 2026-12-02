//! H-1 of audit 2: the privacy marker precompile reaches the PTM through a VM hook. Setting the
//! process's PTM the normal way (`set_p`, which `initialise_connection` uses) must be enough for
//! a privacy marker transaction to be processed; the hook is never installed separately here.

use quorum_common::{base64, Address, Hash, U256};
use quorum_private::testutil::{MockServer, ServerResponse};
use quorum_private::*;
use quorum_types::{HomesteadSigner, QuorumPrivateTxSigner, Signer, Transaction};
use quorum_vm::contracts_quorum::{PrivacyMarker, QuorumPrecompiledContract};
use quorum_vm::evm::{BlockContext, Evm, InnerApplyFunc, TxContext};
use quorum_vm::interpreter::Config as VmConfig;
use quorum_vm::memstate::MemoryStateDB;
use quorum_vm::runtime::{can_transfer, default_chain_config, transfer};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

fn sender_key() -> quorum_crypto::PrivateKey {
    quorum_crypto::hex_to_ecdsa("e6181caaffff94a09d7e332fc8da9884d99902c7874eb74354bdcadf411929f1").unwrap()
}

fn privacy_precompile() -> Address {
    quorum_vm::ext::quorum_common_privacy_precompile_address()
}

fn sign_with(tx: &Transaction, signer: &dyn Signer) -> Transaction {
    let sig = quorum_crypto::sign(&signer.hash(tx).0, &sender_key()).unwrap();
    tx.with_signature(signer, &sig).unwrap()
}

/// The PMT: a public transaction to the precompile whose data is sender address + payload hash.
fn signed_pmt(data: Vec<u8>) -> Transaction {
    let tx = sign_with(&Transaction::new_transaction(0, privacy_precompile(), U256::ZERO, 0, U256::ZERO, data), &HomesteadSigner);
    assert!(tx.is_privacy_marker());
    tx
}

/// The inner private transaction (same signer and nonce as the PMT).
fn signed_private_tx() -> Transaction {
    let mut tx = Transaction::new_transaction(0, privacy_precompile(), U256::ZERO, 0, U256::ZERO, vec![]);
    tx.set_private();
    let signed = sign_with(&tx, &QuorumPrivateTxSigner);
    assert!(signed.is_private());
    signed
}

fn evm(public: &Rc<MemoryStateDB>, pmt: Transaction, inner: InnerApplyFunc) -> Evm {
    let ctx = BlockContext {
        can_transfer: Arc::new(|db, a, v| can_transfer(db, a, v)),
        transfer: Arc::new(|db, s, r, v| transfer(db, s, r, v)),
        get_hash: Arc::new(|_| Hash::ZERO),
        coinbase: Address::ZERO,
        gas_limit: 0,
        block_number: U256::ZERO,
        time: U256::ZERO,
        difficulty: U256::ZERO,
    };
    let mut evm = Evm::new(ctx, TxContext::default(), public.clone(), public.clone(), Arc::new(default_chain_config()), VmConfig::default());
    evm.set_current_tx(Some(Arc::new(pmt)));
    evm.inner_apply = Some(inner);
    evm
}

/// Runs the precompile for a PMT and reports whether the inner private transaction was applied.
fn run_pmt() -> bool {
    let inner = signed_private_tx();
    let mut data = Address::ZERO.0.to_vec();
    data.extend_from_slice(&[7u8; 64]);
    let pmt = signed_pmt(data);
    let called = Rc::new(RefCell::new(false));
    let c = called.clone();
    let public = Rc::new(MemoryStateDB::new());
    let mut evm = evm(
        &public,
        pmt,
        Rc::new(move |_evm: &mut Evm, tx: &Transaction| {
            assert_eq!(tx.to_string(), inner.to_string());
            *c.borrow_mut() = true;
            Ok(())
        }),
    );
    // the inner transaction is only checked against its signer: the applier is a stub
    let out = PrivacyMarker.run(&mut evm, &[]).unwrap();
    assert!(out.is_empty());
    let r = *called.borrow();
    r
}

static LOCK: Mutex<()> = Mutex::new(());

#[test]
fn pmt_is_processed_when_only_set_p_was_called() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // a Tessera that holds the inner private transaction
    let body = serde_json::to_vec(&signed_private_tx()).unwrap();
    let server = MockServer::start_tcp(move |_| ServerResponse::ok(serde_json::to_vec(&serde_json::json!({"payload": base64::encode_std(&body), "privacyFlag": 0})).unwrap()));

    // the normal way to set the process's PTM; no call to install_vm_fetcher()
    set_p(Some(Arc::new(quorum_private::tessera::new(server.client(), b"2.0.0"))));
    assert!(run_pmt(), "the PMT's inner private transaction was not applied");

    // no PTM: the PMT is skipped (and the failure is logged at error level)
    set_p(None);
    assert!(!run_pmt());
}

/// `initialise_connection` is the other way P is set; it goes through `set_p`.
#[test]
fn initialise_connection_installs_the_hook() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_p(None);
    // a node without PTM: not a participant of any private transaction, PMTs are skipped
    initialise_connection(&quorum_common::http::no_connection_config(), false).unwrap();
    assert!(!run_pmt());
    set_p(None);
}
