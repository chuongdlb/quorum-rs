//! Port of `core/vm/interface.go`.
//!
//! The Go `StateDB` interface is a trait here. All methods take `&self`: the EVM keeps two
//! handles (public and private state, which may be the very same object) and Go freely aliases
//! them, so implementations use interior mutability (e.g. `RefCell`). Handles are `Rc<dyn StateDB>`.

use crate::privacy::PrivacyMetadata;
use quorum_common::{Address, Hash, U256};
use crate::ext::{AccessList, Log};
use std::collections::HashMap;
use std::sync::Arc;

/// Contract code as handed out by the state: cheap to clone, never copied by the EVM.
pub type Code = Arc<Vec<u8>>;

/// A shared empty code handle (no allocation per call).
pub fn empty_code() -> Code {
    static EMPTY: std::sync::OnceLock<Code> = std::sync::OnceLock::new();
    EMPTY.get_or_init(|| Arc::new(Vec::new())).clone()
}

/// Error type for the fallible state accessors (Go `error`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateError(pub String);

impl std::fmt::Display for StateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for StateError {}

/// Quorum: `AccountExtraDataStateGetter`.
pub trait AccountExtraDataStateGetter {
    /// Return `None` for public contract
    fn get_privacy_metadata(&self, addr: &Address) -> Result<Option<PrivacyMetadata>, StateError>;
    fn get_managed_parties(&self, addr: &Address) -> Result<Vec<String>, StateError>;
}

/// Quorum: `AccountExtraDataStateSetter`.
pub trait AccountExtraDataStateSetter {
    fn set_privacy_metadata(&self, addr: &Address, pm: Option<PrivacyMetadata>);
    fn set_managed_parties(&self, addr: &Address, managed_parties: Vec<String>);
}

/// Minimal read access to a storage trie (`state.Trie` as used through `StateDB.StorageTrie`).
pub trait StorageTrie {
    /// `TryGet`
    fn try_get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, StateError>;
    /// `Hash`
    fn hash(&self) -> Hash;
    /// `Prove`: the proof nodes along the path of `key`.
    fn prove(&self, key: &[u8]) -> Result<Vec<Vec<u8>>, StateError>;
}

/// Quorum uses a cut-down StateDB, `MinimalApiState`.
pub trait MinimalApiState: AccountExtraDataStateGetter {
    fn get_balance(&self, addr: &Address) -> U256;
    fn set_balance(&self, addr: &Address, balance: &U256);
    fn get_code(&self, addr: &Address) -> Code;
    fn get_state(&self, a: &Address, b: &Hash) -> Hash;
    fn get_nonce(&self, addr: &Address) -> u64;
    fn set_nonce(&self, addr: &Address, nonce: u64);
    fn set_code(&self, addr: &Address, code: Vec<u8>);

    /// RLP-encoded of the state object in a given address.
    /// Throw error if no state object is found
    fn get_rlp_encoded_state_object(&self, addr: &Address) -> Result<Vec<u8>, StateError>;
    fn get_proof(&self, addr: &Address) -> Result<Vec<Vec<u8>>, StateError>;
    fn get_storage_proof(&self, addr: &Address, key: &Hash) -> Result<Vec<Vec<u8>>, StateError>;
    fn storage_trie(&self, addr: &Address) -> Option<Box<dyn StorageTrie>>;
    fn error(&self) -> Option<StateError>;
    fn get_code_hash(&self, addr: &Address) -> Hash;
    fn set_state(&self, addr: &Address, key: &Hash, value: &Hash);
    fn set_storage(&self, addr: &Address, storage: HashMap<Hash, Hash>);
}

/// StateDB is an EVM database for full state querying.
pub trait StateDB: MinimalApiState + AccountExtraDataStateSetter {
    fn create_account(&self, addr: &Address);

    fn sub_balance(&self, addr: &Address, amount: &U256);
    fn add_balance(&self, addr: &Address, amount: &U256);

    fn get_code_size(&self, addr: &Address) -> usize;

    fn add_refund(&self, gas: u64);
    fn sub_refund(&self, gas: u64);
    fn get_refund(&self) -> u64;

    fn get_committed_state(&self, addr: &Address, key: &Hash) -> Hash;

    fn suicide(&self, addr: &Address) -> bool;
    fn has_suicided(&self, addr: &Address) -> bool;

    /// Exist reports whether the given account exists in state.
    /// Notably this should also return true for suicided accounts.
    fn exist(&self, addr: &Address) -> bool;
    /// Empty returns whether the given account is empty. Empty
    /// is defined according to EIP161 (balance = nonce = code = 0).
    fn empty(&self, addr: &Address) -> bool;

    fn prepare_access_list(&self, sender: &Address, dest: Option<&Address>, precompiles: &[Address], tx_accesses: &AccessList);
    fn address_in_access_list(&self, addr: &Address) -> bool;
    /// Returns `(address_ok, slot_ok)`.
    fn slot_in_access_list(&self, addr: &Address, slot: &Hash) -> (bool, bool);
    /// AddAddressToAccessList adds the given address to the access list. This operation is safe to perform
    /// even if the feature/fork is not active yet
    fn add_address_to_access_list(&self, addr: &Address);
    /// AddSlotToAccessList adds the given (address,slot) to the access list. This operation is safe to perform
    /// even if the feature/fork is not active yet
    fn add_slot_to_access_list(&self, addr: &Address, slot: &Hash);

    fn revert_to_snapshot(&self, id: i32);
    fn snapshot(&self) -> i32;

    fn add_log(&self, log: Log);
    fn add_preimage(&self, hash: &Hash, preimage: &[u8]);

    fn for_each_storage(&self, addr: &Address, cb: &mut dyn FnMut(Hash, Hash) -> bool) -> Result<(), StateError>;
}
