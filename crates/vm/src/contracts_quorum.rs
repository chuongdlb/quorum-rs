//! Port of `core/vm/contracts_quorum.go`: the Quorum privacy marker precompile.

use crate::errors::VmError;
use crate::evm::Evm;
use crate::ext::Transaction;
use quorum_common::Address;
use std::sync::{OnceLock, RwLock};

/// QuorumPrecompiledContract is an extended interface for native Quorum contracts. The
/// implementation requires a deterministic gas count based on the input size of the Run
/// method of the contract.
pub trait QuorumPrecompiledContract: Sync {
    /// RequiredPrice calculates the contract gas use
    fn required_gas(&self, input: &[u8]) -> u64;
    /// Run runs the precompiled contract
    fn run(&self, evm: &mut Evm, input: &[u8]) -> Result<Vec<u8>, VmError>;
}

/// Provider of `private.FetchPrivateTransaction` (the private transaction manager client).
/// Returns `Ok(None)` when this node is not a participant of the transaction.
pub trait PrivateTransactionFetcher: Send + Sync {
    fn fetch_private_transaction(&self, data: &[u8]) -> Result<Option<Transaction>, String>;
}

static FETCHER: OnceLock<RwLock<Option<Box<dyn PrivateTransactionFetcher>>>> = OnceLock::new();

/// Installs the private transaction fetcher used by the privacy marker precompile (replaces
/// any previous one).
pub fn set_private_transaction_fetcher(f: Option<Box<dyn PrivateTransactionFetcher>>) {
    *FETCHER.get_or_init(|| RwLock::new(None)).write().unwrap() = f;
}

fn fetch_private_transaction(data: &[u8]) -> Result<Option<Transaction>, String> {
    let guard = FETCHER.get_or_init(|| RwLock::new(None)).read().unwrap();
    match guard.as_ref() {
        Some(f) => f.fetch_private_transaction(data),
        None => Err("private transaction manager not available".to_string()),
    }
}

/// QuorumPrecompiledContracts is the default set of pre-compiled Quorum contracts (with an extended interface).
pub fn quorum_precompiled_contract_at(addr: &Address) -> Option<&'static dyn QuorumPrecompiledContract> {
    static PM: PrivacyMarker = PrivacyMarker;
    if *addr == crate::ext::quorum_common_privacy_precompile_address() {
        Some(&PM)
    } else {
        None
    }
}

/// RunQuorumPrecompiledContract runs and evaluates the output of an extended precompiled contract.
/// It returns
/// - the returned bytes,
/// - the _remaining_ gas,
/// - any error that occurred
pub fn run_quorum_precompiled_contract(
    evm: &mut Evm,
    p: &dyn QuorumPrecompiledContract,
    input: &[u8],
    supplied_gas: u64,
) -> (Vec<u8>, u64, Option<VmError>) {
    let gas_cost = p.required_gas(input);
    if supplied_gas < gas_cost {
        return (Vec::new(), 0, Some(VmError::OutOfGas));
    }
    let supplied_gas = supplied_gas - gas_cost;
    match p.run(evm, input) {
        Ok(output) => (output, supplied_gas, None),
        Err(e) => (Vec::new(), supplied_gas, Some(e)),
    }
}

pub struct PrivacyMarker;

impl QuorumPrecompiledContract for PrivacyMarker {
    fn required_gas(&self, _input: &[u8]) -> u64 {
        0
    }

    /// privacyMarker precompile execution
    /// Retrieves private transaction from Tessera and executes it.
    /// If we are not a participant, then just ensure public state remains in sync.
    ///
    ///	input = 20 byte address of sender, 64 byte hash for the private transaction
    fn run(&self, evm: &mut Evm, _input: &[u8]) -> Result<Vec<u8>, VmError> {
        // support vanilla ethereum tests where tx is not set
        let current_tx = match evm.current_tx.clone() {
            None => return Ok(Vec::new()),
            Some(t) => t,
        };

        if evm.depth != 0 || !current_tx.is_privacy_marker() {
            // only supporting direct precompile calls so far
            // Invalid privacy marker precompile execution
            return Ok(Vec::new());
        }

        if current_tx.is_private() {
            // only public transactions can call the precompile
            // PMT is not a public transaction
            return Ok(Vec::new());
        }

        let tx = match fetch_private_transaction(current_tx.data()) {
            // Failed to retrieve inner transaction from private transaction manager
            Err(e) => {
                log::error!("Failed to retrieve inner transaction from private transaction manager err={e} hash={:?}", current_tx.hash());
                return Ok(Vec::new());
            }
            // Not a participant, skipping execution
            Ok(None) => return Ok(Vec::new()),
            Ok(Some(tx)) => tx,
        };

        if !tx.is_private() {
            // should only allow private txns from inside precompile, as many assumptions
            // about how a tx operates are based on its privacy (e.g. which dbs to use, PE checks etc)
            return Ok(Vec::new());
        }
        // validate the private tx is signed, and that it's the same signer as the PMT
        let signed_by = tx.from();
        if signed_by == Address::ZERO || signed_by != current_tx.from() {
            // PMT and inner private transaction have different signers, skipping execution
            return Ok(Vec::new());
        }

        // validate the private tx has the same nonce as the PMT
        if tx.nonce() != current_tx.nonce() {
            // PMT and inner private transaction have different nonces, skipping execution
            return Ok(Vec::new());
        }

        // Unable to apply PMT's inner transaction to EVM, skipping execution (on error)
        let _ = apply_transaction_without_incrementing_nonce(evm, &tx);
        // Inner private transaction applied
        Ok(Vec::new())
    }
}

/// Effectively execute the internal private transaction without incrementing the nonce of the sender account.
/// (1)  make a copy of the sender's starting (i.e. current) account nonce.
/// (2)  decrement the sender's account nonce in the public state so that the internal private transaction (which has the same 'from' and 'nonce' as the outer PMT) can be executed.
/// (3a)  execute the internal private transaction.
/// (3b) if the internal private tx is successfully executed then the sender's account nonce will be incremented back to the starting nonce.
/// (3c) if the execution was unsuccessful then the nonce may not be incremented.
/// (4)  force reset the nonce to the starting value in any case.
fn apply_transaction_without_incrementing_nonce(evm: &mut Evm, tx: &Transaction) -> Result<(), String> {
    let inner_apply = match evm.inner_apply.clone() {
        None => return Err("nil inner apply function".to_string()),
        Some(f) => f,
    };

    let from_addr = evm.current_tx.as_ref().expect("current tx").from();

    let public_state = std::rc::Rc::clone(evm.public_state());
    let starting_nonce = public_state.get_nonce(&from_addr);
    public_state.set_nonce(&from_addr, starting_nonce.wrapping_sub(1));
    let r = inner_apply(evm, tx);
    public_state.set_nonce(&from_addr, starting_nonce);
    r
}
