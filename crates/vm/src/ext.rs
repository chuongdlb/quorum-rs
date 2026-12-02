//! Types the VM borrows from other crates (`core/types`).
//!
//! `Transaction`, `Receipt` and the transaction `PrivacyMetadata` are provided by
//! `quorum-types` once it lands; until then this module holds the minimal surface the EVM
//! needs, so the whole crate compiles against one import point.

pub use quorum_types::{AccessList, AccessTuple, Log, PrivateStateIdentifier};

use quorum_common::{Address, Hash};
use std::cell::RefCell;

/// `types.PrivacyMetadata`: encapsulates privacy information to be attached to a transaction
/// being processed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TxPrivacyMetadata {
    pub privacy_flag: crate::privacy::PrivacyFlagType,
}

/// The slice of `types.Transaction` the EVM reads.
#[derive(Debug, Default)]
pub struct Transaction {
    pub hash: Hash,
    pub from: Address,
    pub to: Option<Address>,
    pub nonce: u64,
    pub data: Vec<u8>,
    pub private: bool,
    pub privacy_metadata: RefCell<Option<TxPrivacyMetadata>>,
}

impl Transaction {
    pub fn is_private(&self) -> bool {
        self.private
    }
    pub fn privacy_metadata(&self) -> Option<TxPrivacyMetadata> {
        *self.privacy_metadata.borrow()
    }
    pub fn set_tx_privacy_metadata(&self, pm: Option<TxPrivacyMetadata>) {
        *self.privacy_metadata.borrow_mut() = pm;
    }
    pub fn data(&self) -> &[u8] {
        &self.data
    }
    pub fn nonce(&self) -> u64 {
        self.nonce
    }
    pub fn from(&self) -> Address {
        self.from
    }
    pub fn hash(&self) -> Hash {
        self.hash
    }
    pub fn is_privacy_marker(&self) -> bool {
        self.to == Some(quorum_common_privacy_precompile_address())
    }
}

/// `common.QuorumPrivacyPrecompileContractAddress()`.
pub fn quorum_common_privacy_precompile_address() -> Address {
    Address::from_slice(&[0x7a])
}

/// `types.Receipt` (opaque to the EVM).
#[derive(Clone, Debug, Default)]
pub struct Receipt;
