//! Port of `core/rawdb/schema.go`: key prefixes and key-building functions.

use std::sync::atomic::AtomicI64;

use quorum_common::Hash;

// The fields below define the low level database schema prefixing.

/// Tracks the current database version.
pub const DATABASE_VERSION_KEY: &[u8] = b"DatabaseVersion";
/// Tracks the latest known header's hash.
pub const HEAD_HEADER_KEY: &[u8] = b"LastHeader";
/// Tracks the latest known full block's hash.
pub const HEAD_BLOCK_KEY: &[u8] = b"LastBlock";
/// Tracks the latest known incomplete block's hash during fast sync.
pub const HEAD_FAST_BLOCK_KEY: &[u8] = b"LastFast";
/// Tracks the last pivot block used by fast sync (to reenable on sethead).
pub const LAST_PIVOT_KEY: &[u8] = b"LastPivot";
/// Tracks the number of trie entries imported during fast sync.
pub const FAST_TRIE_PROGRESS_KEY: &[u8] = b"TrieSync";
/// Flags that the snapshot should not be maintained due to initial sync.
pub const SNAPSHOT_DISABLED_KEY: &[u8] = b"SnapshotDisabled";
/// Tracks the hash of the last snapshot.
pub const SNAPSHOT_ROOT_KEY: &[u8] = b"SnapshotRoot";
/// Tracks the in-memory diff layers across restarts.
pub const SNAPSHOT_JOURNAL_KEY: &[u8] = b"SnapshotJournal";
/// Tracks the snapshot generation marker across restarts.
pub const SNAPSHOT_GENERATOR_KEY: &[u8] = b"SnapshotGenerator";
/// Tracks the snapshot recovery marker across restarts.
pub const SNAPSHOT_RECOVERY_KEY: &[u8] = b"SnapshotRecovery";
/// Tracks the snapshot sync status across restarts.
pub const SNAPSHOT_SYNC_STATUS_KEY: &[u8] = b"SnapshotSyncStatus";
/// Tracks the oldest block whose transactions have been indexed.
pub const TX_INDEX_TAIL_KEY: &[u8] = b"TransactionIndexTail";
/// Tracks the transaction lookup limit during fast sync.
pub const FAST_TX_LOOKUP_LIMIT_KEY: &[u8] = b"FastTransactionLookupLimit";
/// Tracks the list of bad blocks seen by local.
pub const BAD_BLOCK_KEY: &[u8] = b"InvalidBlock";
/// Tracks the list of local crashes.
pub const UNCLEAN_SHUTDOWN_KEY: &[u8] = b"unclean-shutdown";

// Data item prefixes (single byte to avoid mixing data types, avoid `i`, used for indexes).
pub const HEADER_PREFIX: &[u8] = b"h"; // headerPrefix + num (uint64 big endian) + hash -> header
pub const HEADER_TD_SUFFIX: &[u8] = b"t"; // headerPrefix + num + hash + headerTDSuffix -> td
pub const HEADER_HASH_SUFFIX: &[u8] = b"n"; // headerPrefix + num + headerHashSuffix -> hash
pub const HEADER_NUMBER_PREFIX: &[u8] = b"H"; // headerNumberPrefix + hash -> num

pub const BLOCK_BODY_PREFIX: &[u8] = b"b"; // blockBodyPrefix + num + hash -> block body
pub const BLOCK_RECEIPTS_PREFIX: &[u8] = b"r"; // blockReceiptsPrefix + num + hash -> block receipts

pub const TX_LOOKUP_PREFIX: &[u8] = b"l"; // txLookupPrefix + hash -> transaction/receipt lookup metadata
pub const BLOOM_BITS_PREFIX: &[u8] = b"B"; // bloomBitsPrefix + bit (u16 BE) + section (u64 BE) + hash
pub const SNAPSHOT_ACCOUNT_PREFIX: &[u8] = b"a"; // SnapshotAccountPrefix + account hash -> account trie value
pub const SNAPSHOT_STORAGE_PREFIX: &[u8] = b"o"; // SnapshotStoragePrefix + account hash + storage hash
pub const CODE_PREFIX: &[u8] = b"c"; // CodePrefix + code hash -> account code

pub const PREIMAGE_PREFIX: &[u8] = b"secure-key-"; // preimagePrefix + hash -> preimage
pub const CONFIG_PREFIX: &[u8] = b"ethereum-config-"; // config prefix for the db

/// The data table of a chain indexer to track its progress (`BloomBitsIndexPrefix`).
pub const BLOOM_BITS_INDEX_PREFIX: &[u8] = b"iB";

/// Go metrics counter `db/preimage/total` (the metrics package is not ported; the value
/// is kept here so a metrics registry can read it).
pub static PREIMAGE_COUNTER: AtomicI64 = AtomicI64::new(0);
/// Go metrics counter `db/preimage/hits`.
pub static PREIMAGE_HIT_COUNTER: AtomicI64 = AtomicI64::new(0);

/// Name of the freezer header table.
pub const FREEZER_HEADER_TABLE: &str = "headers";
/// Name of the freezer canonical hash table.
pub const FREEZER_HASH_TABLE: &str = "hashes";
/// Name of the freezer block body table.
pub const FREEZER_BODIES_TABLE: &str = "bodies";
/// Name of the freezer receipts table.
pub const FREEZER_RECEIPT_TABLE: &str = "receipts";
/// Name of the freezer total difficulty table.
pub const FREEZER_DIFFICULTY_TABLE: &str = "diffs";

/// Go `FreezerNoSnappy`: whether compression is disabled for the ancient tables. Hashes
/// and difficulties don't compress well. Returns `None` for an unknown table.
pub fn freezer_no_snappy(table: &str) -> Option<bool> {
    match table {
        FREEZER_HEADER_TABLE => Some(false),
        FREEZER_HASH_TABLE => Some(true),
        FREEZER_BODIES_TABLE => Some(false),
        FREEZER_RECEIPT_TABLE => Some(false),
        FREEZER_DIFFICULTY_TABLE => Some(true),
        _ => None,
    }
}

/// Go `LegacyTxLookupEntry`: the legacy TxLookupEntry definition with some unnecessary fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LegacyTxLookupEntry {
    pub block_hash: Hash,
    pub block_index: u64,
    pub index: u64,
}

fn concat(parts: &[&[u8]]) -> Vec<u8> {
    let mut v = Vec::with_capacity(parts.iter().map(|p| p.len()).sum());
    for p in parts {
        v.extend_from_slice(p);
    }
    v
}

/// Go `encodeBlockNumber`: a block number as big endian uint64.
pub fn encode_block_number(number: u64) -> [u8; 8] {
    number.to_be_bytes()
}

/// `headerPrefix + num (uint64 big endian)`.
pub fn header_key_prefix(number: u64) -> Vec<u8> {
    concat(&[HEADER_PREFIX, &encode_block_number(number)])
}

/// `headerPrefix + num (uint64 big endian) + hash`.
pub fn header_key(number: u64, hash: &Hash) -> Vec<u8> {
    concat(&[HEADER_PREFIX, &encode_block_number(number), hash.as_bytes()])
}

/// `headerPrefix + num (uint64 big endian) + hash + headerTDSuffix`.
pub fn header_td_key(number: u64, hash: &Hash) -> Vec<u8> {
    let mut k = header_key(number, hash);
    k.extend_from_slice(HEADER_TD_SUFFIX);
    k
}

/// `headerPrefix + num (uint64 big endian) + headerHashSuffix`.
pub fn header_hash_key(number: u64) -> Vec<u8> {
    concat(&[HEADER_PREFIX, &encode_block_number(number), HEADER_HASH_SUFFIX])
}

/// `headerNumberPrefix + hash`.
pub fn header_number_key(hash: &Hash) -> Vec<u8> {
    concat(&[HEADER_NUMBER_PREFIX, hash.as_bytes()])
}

/// `blockBodyPrefix + num (uint64 big endian) + hash`.
pub fn block_body_key(number: u64, hash: &Hash) -> Vec<u8> {
    concat(&[BLOCK_BODY_PREFIX, &encode_block_number(number), hash.as_bytes()])
}

/// `blockReceiptsPrefix + num (uint64 big endian) + hash`.
pub fn block_receipts_key(number: u64, hash: &Hash) -> Vec<u8> {
    concat(&[BLOCK_RECEIPTS_PREFIX, &encode_block_number(number), hash.as_bytes()])
}

/// `txLookupPrefix + hash`.
pub fn tx_lookup_key(hash: &Hash) -> Vec<u8> {
    concat(&[TX_LOOKUP_PREFIX, hash.as_bytes()])
}

/// `SnapshotAccountPrefix + hash`.
pub fn account_snapshot_key(hash: &Hash) -> Vec<u8> {
    concat(&[SNAPSHOT_ACCOUNT_PREFIX, hash.as_bytes()])
}

/// `SnapshotStoragePrefix + account hash + storage hash`.
pub fn storage_snapshot_key(account_hash: &Hash, storage_hash: &Hash) -> Vec<u8> {
    concat(&[SNAPSHOT_STORAGE_PREFIX, account_hash.as_bytes(), storage_hash.as_bytes()])
}

/// `SnapshotStoragePrefix + account hash`.
pub fn storage_snapshots_key(account_hash: &Hash) -> Vec<u8> {
    concat(&[SNAPSHOT_STORAGE_PREFIX, account_hash.as_bytes()])
}

/// `bloomBitsPrefix + bit (uint16 big endian) + section (uint64 big endian) + hash`.
pub fn bloom_bits_key(bit: u32, section: u64, hash: &Hash) -> Vec<u8> {
    let mut key = Vec::with_capacity(11 + 32);
    key.extend_from_slice(BLOOM_BITS_PREFIX);
    key.extend_from_slice(&[0u8; 10]);
    key.extend_from_slice(hash.as_bytes());
    key[1..3].copy_from_slice(&(bit as u16).to_be_bytes());
    key[3..11].copy_from_slice(&section.to_be_bytes());
    key
}

/// `preimagePrefix + hash`.
pub fn preimage_key(hash: &Hash) -> Vec<u8> {
    concat(&[PREIMAGE_PREFIX, hash.as_bytes()])
}

/// `CodePrefix + hash`.
pub fn code_key(hash: &Hash) -> Vec<u8> {
    concat(&[CODE_PREFIX, hash.as_bytes()])
}

/// Go `IsCodeKey`: reports whether the key is a contract code key and returns the raw
/// code hash if so.
pub fn is_code_key(key: &[u8]) -> Option<&[u8]> {
    if key.starts_with(CODE_PREFIX) && key.len() == 32 + CODE_PREFIX.len() {
        Some(&key[CODE_PREFIX.len()..])
    } else {
        None
    }
}

/// `configPrefix + hash`.
pub fn config_key(hash: &Hash) -> Vec<u8> {
    concat(&[CONFIG_PREFIX, hash.as_bytes()])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys() {
        let h = Hash([0xab; 32]);
        assert_eq!(header_key(1, &h)[..9], [b'h', 0, 0, 0, 0, 0, 0, 0, 1]);
        assert_eq!(header_key(1, &h).len(), 41);
        assert_eq!(header_hash_key(0x0102), [b'h', 0, 0, 0, 0, 0, 0, 1, 2, b'n']);
        let k = bloom_bits_key(0x0102, 0x0304, &h);
        assert_eq!(k.len(), 43);
        assert_eq!(&k[..11], &[b'B', 1, 2, 0, 0, 0, 0, 0, 0, 3, 4]);
        assert!(is_code_key(&code_key(&h)).is_some());
        assert!(is_code_key(b"c").is_none());
        assert_eq!(freezer_no_snappy("hashes"), Some(true));
    }
}
