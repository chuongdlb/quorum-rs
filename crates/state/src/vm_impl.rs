//! `quorum_vm::StateDB` for [`StateDb`].

use crate::extra_data::PrivacyMetadata;
use crate::statedb::{ProofList, StateDb};
use quorum_common::{Address, Hash, U256};
use quorum_types::{AccessList, Log};
use quorum_vm::interface::{
    AccountExtraDataStateGetter, AccountExtraDataStateSetter, Code, MinimalApiState, StateDB, StateError, StorageTrie,
};
use std::cell::RefCell;
use std::collections::HashMap;

fn err(s: String) -> StateError {
    StateError(s)
}

impl AccountExtraDataStateGetter for StateDb {
    fn get_privacy_metadata(&self, addr: &Address) -> Result<Option<PrivacyMetadata>, StateError> {
        StateDb::get_privacy_metadata(self, addr).map_err(err)
    }

    fn get_managed_parties(&self, addr: &Address) -> Result<Vec<String>, StateError> {
        StateDb::get_managed_parties(self, addr).map_err(err)
    }
}

impl AccountExtraDataStateSetter for StateDb {
    fn set_privacy_metadata(&self, addr: &Address, pm: Option<PrivacyMetadata>) {
        StateDb::set_privacy_metadata(self, addr, pm)
    }

    fn set_managed_parties(&self, addr: &Address, managed_parties: Vec<String>) {
        StateDb::set_managed_parties(self, addr, managed_parties)
    }
}

struct SecureStorageTrie(RefCell<quorum_trie::SecureTrie>);

impl StorageTrie for SecureStorageTrie {
    fn try_get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, StateError> {
        self.0.borrow_mut().try_get(key).map_err(|e| err(e.to_string()))
    }
    fn hash(&self) -> Hash {
        self.0.borrow_mut().hash()
    }
    fn prove(&self, key: &[u8]) -> Result<Vec<Vec<u8>>, StateError> {
        let proof = ProofList::default();
        self.0.borrow_mut().prove(key, 0, &proof).map_err(|e| err(e.to_string()))?;
        Ok(proof.into_inner())
    }
}

impl MinimalApiState for StateDb {
    fn get_balance(&self, addr: &Address) -> U256 {
        StateDb::get_balance(self, addr)
    }
    fn set_balance(&self, addr: &Address, balance: &U256) {
        StateDb::set_balance(self, addr, balance)
    }
    fn get_code(&self, addr: &Address) -> Code {
        StateDb::get_code(self, addr)
    }
    fn get_state(&self, a: &Address, b: &Hash) -> Hash {
        StateDb::get_state(self, a, b)
    }
    fn get_nonce(&self, addr: &Address) -> u64 {
        StateDb::get_nonce(self, addr)
    }
    fn set_nonce(&self, addr: &Address, nonce: u64) {
        StateDb::set_nonce(self, addr, nonce)
    }
    fn set_code(&self, addr: &Address, code: Vec<u8>) {
        StateDb::set_code(self, addr, code)
    }
    fn get_rlp_encoded_state_object(&self, addr: &Address) -> Result<Vec<u8>, StateError> {
        StateDb::get_rlp_encoded_state_object(self, addr).map_err(err)
    }
    fn get_proof(&self, addr: &Address) -> Result<Vec<Vec<u8>>, StateError> {
        StateDb::get_proof(self, addr).map_err(err)
    }
    fn get_storage_proof(&self, addr: &Address, key: &Hash) -> Result<Vec<Vec<u8>>, StateError> {
        StateDb::get_storage_proof(self, addr, key).map_err(err)
    }
    fn storage_trie(&self, addr: &Address) -> Option<Box<dyn StorageTrie>> {
        StateDb::storage_trie(self, addr).map(|t| Box::new(SecureStorageTrie(RefCell::new(t))) as Box<dyn StorageTrie>)
    }
    fn error(&self) -> Option<StateError> {
        StateDb::error(self).map(err)
    }
    fn get_code_hash(&self, addr: &Address) -> Hash {
        StateDb::get_code_hash(self, addr)
    }
    fn set_state(&self, addr: &Address, key: &Hash, value: &Hash) {
        StateDb::set_state(self, addr, key, value)
    }
    fn set_storage(&self, addr: &Address, storage: HashMap<Hash, Hash>) {
        StateDb::set_storage(self, addr, storage)
    }
}

impl StateDB for StateDb {
    fn create_account(&self, addr: &Address) {
        StateDb::create_account(self, addr)
    }
    fn sub_balance(&self, addr: &Address, amount: &U256) {
        StateDb::sub_balance(self, addr, amount)
    }
    fn add_balance(&self, addr: &Address, amount: &U256) {
        StateDb::add_balance(self, addr, amount)
    }
    fn get_code_size(&self, addr: &Address) -> usize {
        StateDb::get_code_size(self, addr)
    }
    fn add_refund(&self, gas: u64) {
        StateDb::add_refund(self, gas)
    }
    fn sub_refund(&self, gas: u64) {
        StateDb::sub_refund(self, gas)
    }
    fn get_refund(&self) -> u64 {
        StateDb::get_refund(self)
    }
    fn get_committed_state(&self, addr: &Address, key: &Hash) -> Hash {
        StateDb::get_committed_state(self, addr, key)
    }
    fn suicide(&self, addr: &Address) -> bool {
        StateDb::suicide(self, addr)
    }
    fn has_suicided(&self, addr: &Address) -> bool {
        StateDb::has_suicided(self, addr)
    }
    fn exist(&self, addr: &Address) -> bool {
        StateDb::exist(self, addr)
    }
    fn empty(&self, addr: &Address) -> bool {
        StateDb::empty(self, addr)
    }
    fn prepare_access_list(&self, sender: &Address, dest: Option<&Address>, precompiles: &[Address], tx_accesses: &AccessList) {
        let list: Vec<(Address, Vec<Hash>)> = tx_accesses.0.iter().map(|t| (t.address, t.storage_keys.clone())).collect();
        StateDb::prepare_access_list(self, sender, dest, precompiles, &list)
    }
    fn address_in_access_list(&self, addr: &Address) -> bool {
        StateDb::address_in_access_list(self, addr)
    }
    fn slot_in_access_list(&self, addr: &Address, slot: &Hash) -> (bool, bool) {
        StateDb::slot_in_access_list(self, addr, slot)
    }
    fn add_address_to_access_list(&self, addr: &Address) {
        StateDb::add_address_to_access_list(self, addr)
    }
    fn add_slot_to_access_list(&self, addr: &Address, slot: &Hash) {
        StateDb::add_slot_to_access_list(self, addr, slot)
    }
    fn revert_to_snapshot(&self, id: i32) {
        StateDb::revert_to_snapshot(self, id)
    }
    fn snapshot(&self) -> i32 {
        StateDb::snapshot(self)
    }
    fn add_log(&self, log: Log) {
        StateDb::add_log(self, log)
    }
    fn add_preimage(&self, hash: &Hash, preimage: &[u8]) {
        StateDb::add_preimage(self, hash, preimage)
    }
    fn for_each_storage(&self, addr: &Address, cb: &mut dyn FnMut(Hash, Hash) -> bool) -> Result<(), StateError> {
        StateDb::for_each_storage(self, addr, cb).map_err(err)
    }
}
