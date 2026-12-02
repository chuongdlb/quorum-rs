//! The block-type independent accessors of `core/rawdb/accessors_chain.go`: hashes, numbers,
//! head pointers, metadata counters and raw RLP blobs. These are the pieces the freezer
//! needs; header/body/receipt decoding accessors (`ReadHeader`, `ReadBody`, `WriteBlock`, ...)
//! need `core/types` and come with `quorum-types`.
//!
//! Functions that Go declares on `ethdb.Reader` (ancient fallbacks) are provided here only in
//! the key-value variant that Go's `nofreezedb` produces (every `Ancient` call fails), which
//! is how the freezer itself uses them.

use quorum_common::Hash;
use quorum_rlp as rlp;

use super::crit;
use super::schema::*;
use crate::{Iteratee, KeyValueReader, KeyValueWriter};

/// Go `common.BytesToHash`: right-aligns (or keeps the last 32 bytes of) the input.
pub fn bytes_to_hash(b: &[u8]) -> Hash {
    let mut h = [0u8; 32];
    if b.len() > 32 {
        h.copy_from_slice(&b[b.len() - 32..]);
    } else {
        h[32 - b.len()..].copy_from_slice(b);
    }
    Hash(h)
}

/// Go `ReadCanonicalHash` for a store without ancients (`nofreezedb`).
pub fn read_canonical_hash_kv(db: &dyn KeyValueReader, number: u64) -> Hash {
    let data = db.get(&header_hash_key(number)).unwrap_or_default();
    if data.is_empty() {
        return Hash::default();
    }
    bytes_to_hash(&data)
}

/// Go `WriteCanonicalHash`.
pub fn write_canonical_hash(db: &dyn KeyValueWriter, hash: &Hash, number: u64) {
    if let Err(e) = db.put(&header_hash_key(number), hash.as_bytes()) {
        crit("Failed to store number to hash mapping", &e);
    }
}

/// Go `DeleteCanonicalHash`.
pub fn delete_canonical_hash(db: &dyn KeyValueWriter, number: u64) {
    if let Err(e) = db.delete(&header_hash_key(number)) {
        crit("Failed to delete number to hash mapping", &e);
    }
}

/// Go `ReadAllHashes`: retrieves all the hashes assigned to blocks at a certain heights,
/// both canonical and reorged forks included.
pub fn read_all_hashes(db: &dyn Iteratee, number: u64) -> Vec<Hash> {
    let prefix = header_key_prefix(number);
    let mut hashes = Vec::with_capacity(1);
    let mut it = db.new_iterator(&prefix, &[]);
    while it.next() {
        let key = it.key();
        if key.len() == prefix.len() + 32 {
            hashes.push(bytes_to_hash(&key[key.len() - 32..]));
        }
    }
    it.release();
    hashes
}

/// Go `ReadAllCanonicalHashes`: retrieves all canonical number and hash mappings in
/// `[from, to)`, at most `limit` of them.
pub fn read_all_canonical_hashes(db: &dyn Iteratee, from: u64, to: u64, limit: usize) -> (Vec<u64>, Vec<Hash>) {
    if limit == 0 {
        return (Vec::new(), Vec::new());
    }
    let (mut numbers, mut hashes) = (Vec::new(), Vec::new());
    let (start, end) = (header_hash_key(from), header_hash_key(to));
    let mut it = db.new_iterator(&[], &start);
    while it.next() {
        if it.key() >= &end[..] {
            break;
        }
        let key = it.key();
        if key.len() == HEADER_PREFIX.len() + 8 + 1 && key[key.len() - 1..] == *HEADER_HASH_SUFFIX {
            let n = u64::from_be_bytes(key[HEADER_PREFIX.len()..HEADER_PREFIX.len() + 8].try_into().unwrap());
            numbers.push(n);
            hashes.push(bytes_to_hash(it.value()));
            if numbers.len() >= limit {
                break;
            }
        }
    }
    it.release();
    (numbers, hashes)
}

/// Go `ReadHeaderNumber`: the number assigned to a hash, `None` when absent or malformed.
pub fn read_header_number(db: &dyn KeyValueReader, hash: &Hash) -> Option<u64> {
    let data = db.get(&header_number_key(hash)).unwrap_or_default();
    if data.len() != 8 {
        return None;
    }
    Some(u64::from_be_bytes(data.try_into().unwrap()))
}

/// Go `WriteHeaderNumber`.
pub fn write_header_number(db: &dyn KeyValueWriter, hash: &Hash, number: u64) {
    if let Err(e) = db.put(&header_number_key(hash), &encode_block_number(number)) {
        crit("Failed to store hash to number mapping", &e);
    }
}

/// Go `DeleteHeaderNumber`.
pub fn delete_header_number(db: &dyn KeyValueWriter, hash: &Hash) {
    if let Err(e) = db.delete(&header_number_key(hash)) {
        crit("Failed to delete hash to number mapping", &e);
    }
}

fn read_hash_key(db: &dyn KeyValueReader, key: &[u8]) -> Hash {
    let data = db.get(key).unwrap_or_default();
    if data.is_empty() {
        return Hash::default();
    }
    bytes_to_hash(&data)
}

/// Go `ReadHeadHeaderHash`.
pub fn read_head_header_hash(db: &dyn KeyValueReader) -> Hash {
    read_hash_key(db, HEAD_HEADER_KEY)
}

/// Go `WriteHeadHeaderHash`.
pub fn write_head_header_hash(db: &dyn KeyValueWriter, hash: &Hash) {
    if let Err(e) = db.put(HEAD_HEADER_KEY, hash.as_bytes()) {
        crit("Failed to store last header's hash", &e);
    }
}

/// Go `ReadHeadBlockHash`.
pub fn read_head_block_hash(db: &dyn KeyValueReader) -> Hash {
    read_hash_key(db, HEAD_BLOCK_KEY)
}

/// Go `WriteHeadBlockHash`.
pub fn write_head_block_hash(db: &dyn KeyValueWriter, hash: &Hash) {
    if let Err(e) = db.put(HEAD_BLOCK_KEY, hash.as_bytes()) {
        crit("Failed to store last block's hash", &e);
    }
}

/// Go `ReadHeadFastBlockHash`.
pub fn read_head_fast_block_hash(db: &dyn KeyValueReader) -> Hash {
    read_hash_key(db, HEAD_FAST_BLOCK_KEY)
}

/// Go `WriteHeadFastBlockHash`.
pub fn write_head_fast_block_hash(db: &dyn KeyValueWriter, hash: &Hash) {
    if let Err(e) = db.put(HEAD_FAST_BLOCK_KEY, hash.as_bytes()) {
        crit("Failed to store last fast block's hash", &e);
    }
}

/// Go `ReadLastPivotNumber`.
pub fn read_last_pivot_number(db: &dyn KeyValueReader) -> Option<u64> {
    let data = db.get(LAST_PIVOT_KEY).unwrap_or_default();
    if data.is_empty() {
        return None;
    }
    match rlp::decode::<u64>(&data) {
        Ok(p) => Some(p),
        Err(e) => {
            eprintln!("ERROR Invalid pivot block number in database err={e}");
            None
        }
    }
}

/// Go `WriteLastPivotNumber`.
pub fn write_last_pivot_number(db: &dyn KeyValueWriter, pivot: u64) {
    let enc = rlp::encode(&pivot);
    if let Err(e) = db.put(LAST_PIVOT_KEY, &enc) {
        crit("Failed to store pivot block number", &e);
    }
}

fn be_trim(v: u64) -> Vec<u8> {
    let b = v.to_be_bytes();
    let skip = b.iter().take_while(|x| **x == 0).count();
    b[skip..].to_vec()
}

/// Go `ReadFastTrieProgress`: the number of tries nodes imported during fast sync.
pub fn read_fast_trie_progress(db: &dyn KeyValueReader) -> u64 {
    let data = db.get(FAST_TRIE_PROGRESS_KEY).unwrap_or_default();
    if data.is_empty() {
        return 0;
    }
    // big.Int.SetBytes(data).Uint64(): the low 64 bits
    data.iter().fold(0u64, |acc, b| (acc << 8) | *b as u64)
}

/// Go `WriteFastTrieProgress`.
pub fn write_fast_trie_progress(db: &dyn KeyValueWriter, count: u64) {
    if let Err(e) = db.put(FAST_TRIE_PROGRESS_KEY, &be_trim(count)) {
        crit("Failed to store fast sync trie progress", &e);
    }
}

fn read_u64_be(db: &dyn KeyValueReader, key: &[u8]) -> Option<u64> {
    let data = db.get(key).unwrap_or_default();
    if data.len() != 8 {
        return None;
    }
    Some(u64::from_be_bytes(data.try_into().unwrap()))
}

/// Go `ReadTxIndexTail`.
pub fn read_tx_index_tail(db: &dyn KeyValueReader) -> Option<u64> {
    read_u64_be(db, TX_INDEX_TAIL_KEY)
}

/// Go `WriteTxIndexTail`.
pub fn write_tx_index_tail(db: &dyn KeyValueWriter, number: u64) {
    if let Err(e) = db.put(TX_INDEX_TAIL_KEY, &encode_block_number(number)) {
        crit("Failed to store the transaction index tail", &e);
    }
}

/// Go `ReadFastTxLookupLimit`.
pub fn read_fast_tx_lookup_limit(db: &dyn KeyValueReader) -> Option<u64> {
    read_u64_be(db, FAST_TX_LOOKUP_LIMIT_KEY)
}

/// Go `WriteFastTxLookupLimit`.
pub fn write_fast_tx_lookup_limit(db: &dyn KeyValueWriter, number: u64) {
    if let Err(e) = db.put(FAST_TX_LOOKUP_LIMIT_KEY, &encode_block_number(number)) {
        crit("Failed to store transaction lookup limit for fast sync", &e);
    }
}

/// Go `ReadHeaderRLP` for a store without ancients: the raw header RLP (empty if absent).
pub fn read_header_rlp_kv(db: &dyn KeyValueReader, hash: &Hash, number: u64) -> Vec<u8> {
    db.get(&header_key(number, hash)).unwrap_or_default()
}

/// Go `ReadBodyRLP` for a store without ancients.
pub fn read_body_rlp_kv(db: &dyn KeyValueReader, hash: &Hash, number: u64) -> Vec<u8> {
    db.get(&block_body_key(number, hash)).unwrap_or_default()
}

/// Go `ReadReceiptsRLP` for a store without ancients.
pub fn read_receipts_rlp_kv(db: &dyn KeyValueReader, hash: &Hash, number: u64) -> Vec<u8> {
    db.get(&block_receipts_key(number, hash)).unwrap_or_default()
}

/// Go `ReadTdRLP` for a store without ancients.
pub fn read_td_rlp_kv(db: &dyn KeyValueReader, hash: &Hash, number: u64) -> Vec<u8> {
    db.get(&header_td_key(number, hash)).unwrap_or_default()
}

/// Parent hash of the header stored under `hash`/`number`, `None` when the header is
/// missing or its RLP is not a list starting with a 32 byte string.
///
/// Stand-in for Go `ReadHeader(...).ParentHash` (see the crate gaps): the freezer only needs
/// existence and the parent hash; a full `types.Header` decode (and its validity checks)
/// arrives with `quorum-types`.
pub fn read_header_parent_hash_kv(db: &dyn KeyValueReader, hash: &Hash, number: u64) -> Option<Hash> {
    let data = read_header_rlp_kv(db, hash, number);
    if data.is_empty() {
        return None;
    }
    let mut buf = &data[..];
    let mut list = rlp::ListDecoder::new(&mut buf).ok()?;
    let parent: [u8; 32] = list.next().ok()?;
    Some(Hash(parent))
}

/// Go `DeleteHeader`.
pub fn delete_header(db: &dyn KeyValueWriter, hash: &Hash, number: u64) {
    delete_header_without_number(db, hash, number);
    if let Err(e) = db.delete(&header_number_key(hash)) {
        crit("Failed to delete hash to number mapping", &e);
    }
}

/// Go `deleteHeaderWithoutNumber`.
pub fn delete_header_without_number(db: &dyn KeyValueWriter, hash: &Hash, number: u64) {
    if let Err(e) = db.delete(&header_key(number, hash)) {
        crit("Failed to delete header", &e);
    }
}

/// Go `DeleteBody`.
pub fn delete_body(db: &dyn KeyValueWriter, hash: &Hash, number: u64) {
    if let Err(e) = db.delete(&block_body_key(number, hash)) {
        crit("Failed to delete block body", &e);
    }
}

/// Go `DeleteTd`.
pub fn delete_td(db: &dyn KeyValueWriter, hash: &Hash, number: u64) {
    if let Err(e) = db.delete(&header_td_key(number, hash)) {
        crit("Failed to delete block total difficulty", &e);
    }
}

/// Go `DeleteReceipts`.
pub fn delete_receipts(db: &dyn KeyValueWriter, hash: &Hash, number: u64) {
    if let Err(e) = db.delete(&block_receipts_key(number, hash)) {
        crit("Failed to delete block receipts", &e);
    }
}

/// Go `DeleteBlock`: removes all block data associated with a hash.
pub fn delete_block(db: &dyn KeyValueWriter, hash: &Hash, number: u64) {
    delete_receipts(db, hash, number);
    delete_header(db, hash, number);
    delete_body(db, hash, number);
    delete_td(db, hash, number);
}

/// Go `DeleteBlockWithoutNumber`: removes all block data associated with a hash, except
/// the hash to number mapping.
pub fn delete_block_without_number(db: &dyn KeyValueWriter, hash: &Hash, number: u64) {
    delete_receipts(db, hash, number);
    delete_header_without_number(db, hash, number);
    delete_body(db, hash, number);
    delete_td(db, hash, number);
}
