//! Port of `core/call_helper.go`: makes it easier to do proper calls against a private and a
//! public state, keeping the nonces of the callers.
//!
//! Differences from Go: Go creates a `BlockChain` per call only to feed `NewEVMBlockContext`
//! (the author is given explicitly so the chain is never consulted); the Rust port passes no
//! chain.

use crate::evm::{new_evm_block_context, new_evm_tx_context};
use crate::gaspool::GasPool;
use quorum_common::{Address, Hash, U256};
use quorum_crypto::PrivateKey;
use quorum_params::QUORUM_TEST_CHAIN_CONFIG;
use quorum_state::{StateDatabase, StateDb};
use quorum_types::{make_signer, sign_tx, Header, QuorumPrivateTxSigner, Signer, Transaction};
use quorum_vm::contract::AccountRef;
use quorum_vm::evm::{Evm, StateHandle};
use quorum_vm::interpreter::Config as VmConfig;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

/// callHelper
pub struct CallHelper {
    nonces: HashMap<Address, u64>,
    pub header: Header,
    pub gp: GasPool,
    pub private_state: Rc<StateDb>,
    pub public_state: Rc<StateDb>,
}

impl CallHelper {
    /// MakeCallHelper returns a new callHelper
    pub fn new() -> CallHelper {
        let db = StateDatabase::new(quorum_ethdb::rawdb::new_memory_database());
        let public_state = Rc::new(StateDb::new(Hash::ZERO, db.clone()).expect("state"));
        let private_state = Rc::new(StateDb::new(Hash::ZERO, db).expect("state"));
        let mut gp = GasPool::default();
        gp.add_gas(5000000);
        CallHelper { nonces: HashMap::new(), header: Header::default(), gp, public_state, private_state }
    }

    /// TxNonce returns the pending nonce
    pub fn tx_nonce(&self, addr: &Address) -> u64 {
        self.nonces.get(addr).copied().unwrap_or(0)
    }

    /// MakeCall makes does a call to the recipient using the given input. It can switch between
    /// private and public by setting the private boolean flag. It returns an error if the call
    /// failed.
    pub fn make_call(&mut self, private: bool, key: &PrivateKey, to: Address, input: &[u8]) -> Result<(), String> {
        let from = quorum_crypto::pubkey_to_address(&key.public_key());

        // these are just stubbed to the same values as in dual_state_test.go
        self.header.number = U256::ZERO;
        self.header.time = 43;
        self.header.difficulty = U256::from(1000488u64);
        self.header.gas_limit = 4700000;

        let config = &*QUORUM_TEST_CHAIN_CONFIG;
        let signer: Box<dyn Signer> = if private { Box::new(QuorumPrivateTxSigner) } else { make_signer(config, &self.header.number) };

        let tx = Transaction::new_transaction(self.tx_nonce(&from), to, U256::ZERO, 1000000, U256::ZERO, input.to_vec());
        let tx = sign_tx(&tx, &*signer, key).map_err(|e| e.to_string())?;
        *self.nonces.entry(from).or_insert(0) += 1;
        let msg = tx.as_message(&*signer).map_err(|e| e.to_string())?;

        let public_state: StateHandle = self.public_state.clone();
        let private_state: StateHandle = if private { self.private_state.clone() } else { self.public_state.clone() };
        let tx_context = new_evm_tx_context(&msg);
        let evm_context = new_evm_block_context(&self.header, None, Some(&from));
        let mut vmenv = Evm::new(evm_context, tx_context, public_state, private_state, Arc::new(config.clone()), VmConfig::default());
        let sender = AccountRef(msg.from());
        // the result and the vm error are ignored, as in Go
        let _ = vmenv.call(&sender, to, msg.data(), 100000000, &U256::ZERO);
        Ok(())
    }
}

impl Default for CallHelper {
    fn default() -> Self {
        Self::new()
    }
}
