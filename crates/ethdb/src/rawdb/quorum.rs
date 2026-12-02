//! Key-only parts of Quorum's `core/rawdb/database_quorum.go` and
//! `accessors_chain_quorum.go`. The receipt-typed accessors (`WritePrivateBlockBloom`,
//! `GetPrivateBlockBloom`) and `HasBadBlock` need `core/types` and are not ported yet.

use quorum_common::{Hash, EMPTY_ROOT_HASH};

use super::schema::encode_block_number;
use crate::{Database, KeyValueReader, KeyValueWriter, Result};

pub const PRIVATE_ROOT_PREFIX: &[u8] = b"P";
pub const PRIVATE_STATES_TRIE_ROOT_PREFIX: &[u8] = b"PSTP";
pub const PRIVATE_BLOOM_PREFIX: &[u8] = b"Pb";
pub const QUORUM_EIP155_ACTIVATED_PREFIX: &[u8] = b"quorum155active";
/// Generic approach to store extra data for an account (PrivacyMetadata is wrapped); kept
/// as-is for backward compatibility.
pub const STATE_ROOT_TO_EXTRA_DATA_ROOT_PREFIX: &[u8] = b"PSR2PMDR";

fn prefixed(prefix: &[u8], rest: &[u8]) -> Vec<u8> {
    let mut k = Vec::with_capacity(prefix.len() + rest.len());
    k.extend_from_slice(prefix);
    k.extend_from_slice(rest);
    k
}

/// Key of the private bloom of block `number` (`privateBloomPrefix + num`).
pub fn private_bloom_key(number: u64) -> Vec<u8> {
    prefixed(PRIVATE_BLOOM_PREFIX, &encode_block_number(number))
}

/// Go `GetIsQuorumEIP155Activated`: whether we have a chain configuration that can't be
/// updated after the EIP155 HF has happened.
pub fn get_is_quorum_eip155_activated(db: &dyn KeyValueReader) -> bool {
    db.get(QUORUM_EIP155_ACTIVATED_PREFIX).map_or(false, |d| d.len() == 1)
}

/// Go `WriteQuorumEIP155Activation`: writes a flag saying the EIP155 HF is enforced.
pub fn write_quorum_eip155_activation(db: &dyn KeyValueWriter) -> Result<()> {
    db.put(QUORUM_EIP155_ACTIVATED_PREFIX, &[1])
}

fn read_hash(db: &dyn KeyValueReader, key: &[u8]) -> Hash {
    // Go common.BytesToHash(nil) is the zero hash; longer input keeps the last 32 bytes
    db.get(key).map(|v| bytes_to_hash(&v)).unwrap_or_default()
}

fn bytes_to_hash(b: &[u8]) -> Hash {
    let mut h = [0u8; 32];
    if b.len() > 32 {
        h.copy_from_slice(&b[b.len() - 32..]);
    } else {
        h[32 - b.len()..].copy_from_slice(b);
    }
    Hash(h)
}

/// Go `GetPrivateStateRoot`.
pub fn get_private_state_root(db: &dyn Database, block_root: &Hash) -> Hash {
    read_hash(db_reader(db), &prefixed(PRIVATE_ROOT_PREFIX, block_root.as_bytes()))
}

/// Go `GetPrivateStatesTrieRoot`.
pub fn get_private_states_trie_root(db: &dyn Database, block_root: &Hash) -> Hash {
    read_hash(db_reader(db), &prefixed(PRIVATE_STATES_TRIE_ROOT_PREFIX, block_root.as_bytes()))
}

/// Go `GetAccountExtraDataRoot`.
pub fn get_account_extra_data_root(db: &dyn KeyValueReader, state_root: &Hash) -> Hash {
    read_hash(db, &prefixed(STATE_ROOT_TO_EXTRA_DATA_ROOT_PREFIX, state_root.as_bytes()))
}

/// Go `WritePrivateStateRoot`.
pub fn write_private_state_root(db: &dyn Database, block_root: &Hash, root: &Hash) -> Result<()> {
    db.put(&prefixed(PRIVATE_ROOT_PREFIX, block_root.as_bytes()), root.as_bytes())
}

/// Go `WritePrivateStatesTrieRoot`.
pub fn write_private_states_trie_root(db: &dyn Database, block_root: &Hash, root: &Hash) -> Result<()> {
    db.put(&prefixed(PRIVATE_STATES_TRIE_ROOT_PREFIX, block_root.as_bytes()), root.as_bytes())
}

/// Go `WriteRootHashMapping`: stores the mapping between the root hash of the state trie
/// and the root hash of the `state.AccountExtraData` trie.
pub fn write_root_hash_mapping(db: &dyn KeyValueWriter, state_root: &Hash, extra_data_root: &Hash) -> Result<()> {
    db.put(&prefixed(STATE_ROOT_TO_EXTRA_DATA_ROOT_PREFIX, state_root.as_bytes()), extra_data_root.as_bytes())
}

fn db_reader(db: &dyn Database) -> &dyn KeyValueReader {
    db
}

/// Go `AccountExtraDataLinker`: maintains the mapping between the root hash of the state
/// trie and the root hash of the `state.AccountExtraData` trie.
pub trait AccountExtraDataLinker {
    /// The root hash of the extra data trie for the given state root; zero hash if not found.
    fn get_account_extra_data_root(&self, state_root: &Hash) -> Hash;
    /// Saves the mapping to persistent storage. Not written if `extra_data_root` is the
    /// empty root.
    fn link(&self, state_root: &Hash, extra_data_root: &Hash) -> Result<()>;
}

/// Go `ethdbAccountExtraDataLinker`, created by `NewAccountExtraDataLinker`.
pub struct EthdbAccountExtraDataLinker<D: Database> {
    db: D,
}

/// Go `NewAccountExtraDataLinker`.
pub fn new_account_extra_data_linker<D: Database>(db: D) -> EthdbAccountExtraDataLinker<D> {
    EthdbAccountExtraDataLinker { db }
}

impl<D: Database> AccountExtraDataLinker for EthdbAccountExtraDataLinker<D> {
    fn get_account_extra_data_root(&self, state_root: &Hash) -> Hash {
        get_account_extra_data_root(&self.db, state_root)
    }

    fn link(&self, state_root: &Hash, extra_data_root: &Hash) -> Result<()> {
        if *extra_data_root != EMPTY_ROOT_HASH {
            return write_root_hash_mapping(&self.db, state_root, extra_data_root);
        }
        Ok(())
    }
}
