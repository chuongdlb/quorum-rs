//! Port of `core/rawdb/accessors_indexes.go`: transaction lookup entries (database formats
//! v3 to v6), transaction/receipt retrieval by hash and the bloom bits store.

use std::sync::Arc;

use quorum_common::Hash;
use quorum_params::ChainConfig;
use quorum_rlp::{self as rlp, Decodable, Encodable};
use quorum_types::{Block, Receipt, Transaction};

use super::accessors_chain::{bytes_to_hash, read_header_number};
use super::accessors_chain_blocks::{read_body, read_canonical_hash, read_receipts};
use super::crit;
use super::schema::*;
use crate::{Database, KeyValueReader, KeyValueWriter, Reader};

impl Encodable for LegacyTxLookupEntry {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        rlp::encode_list(out, |o| {
            self.block_hash.rlp_append(o);
            self.block_index.rlp_append(o);
            self.index.rlp_append(o);
        });
    }
}

impl Decodable for LegacyTxLookupEntry {
    fn rlp_decode(buf: &mut &[u8]) -> rlp::Result<Self> {
        let mut l = rlp::ListDecoder::new_for::<Self>(buf)?;
        let block_hash = l.next()?;
        let block_index = l.next()?;
        let index = l.next()?;
        l.finish()?;
        Ok(LegacyTxLookupEntry { block_hash, block_index, index })
    }
}

/// `new(big.Int).SetBytes(b).Uint64()`: the low 64 bits of the big endian integer.
fn be_low_u64(b: &[u8]) -> u64 {
    b.iter().fold(0u64, |acc, x| (acc << 8) | *x as u64)
}

/// Go `ReadTxLookupEntry`: the block number a transaction hash was included in, handling
/// the v6 (number), v4-v5 (block hash) and v3 (RLP entry) formats.
pub fn read_tx_lookup_entry(db: &dyn Reader, hash: &Hash) -> Option<u64> {
    let data = db.get(&tx_lookup_key(hash)).unwrap_or_default();
    if data.is_empty() {
        return None;
    }
    // Database v6 tx lookup just stores the block number
    if data.len() < 32 {
        return Some(be_low_u64(&data));
    }
    // Database v4-v5 tx lookup format just stores the hash
    if data.len() == 32 {
        return read_header_number(db, &bytes_to_hash(&data));
    }
    // Finally try database v3 tx lookup format
    match rlp::decode::<LegacyTxLookupEntry>(&data) {
        Ok(entry) => Some(entry.block_index),
        Err(e) => {
            eprintln!("ERROR Invalid transaction lookup entry RLP hash={hash} blob={} err={e}", data.iter().map(|b| format!("{b:02x}")).collect::<String>());
            None
        }
    }
}

/// Go `writeTxLookupEntry`.
fn write_tx_lookup_entry(db: &dyn KeyValueWriter, hash: &Hash, number_bytes: &[u8]) {
    if let Err(e) = db.put(&tx_lookup_key(hash), number_bytes) {
        crit("Failed to store transaction lookup entry", &e);
    }
}

/// `new(big.Int).SetUint64(n).Bytes()`.
fn trimmed_be(n: u64) -> Vec<u8> {
    let b = n.to_be_bytes();
    let skip = b.iter().take_while(|x| **x == 0).count();
    b[skip..].to_vec()
}

/// Go `WriteTxLookupEntries`: a positional lookup entry for each of the hashes.
pub fn write_tx_lookup_entries(db: &dyn KeyValueWriter, number: u64, hashes: &[Hash]) {
    let number_bytes = trimmed_be(number);
    for hash in hashes {
        write_tx_lookup_entry(db, hash, &number_bytes);
    }
}

/// Go `WriteTxLookupEntriesByBlock`: a positional lookup entry for every transaction of a
/// block, enabling hash based transaction and receipt lookups.
pub fn write_tx_lookup_entries_by_block(db: &dyn KeyValueWriter, block: &Block) {
    let number_bytes = block.number().to_be_bytes_trimmed_vec();
    for tx in block.transactions() {
        write_tx_lookup_entry(db, &tx.hash(), &number_bytes);
    }
}

/// Go `DeleteTxLookupEntry`: removes all transaction data associated with a hash.
pub fn delete_tx_lookup_entry(db: &dyn KeyValueWriter, hash: &Hash) {
    if let Err(e) = db.delete(&tx_lookup_key(hash)) {
        crit("Failed to delete transaction lookup entry", &e);
    }
}

/// Go `DeleteTxLookupEntries`: removes all transaction lookups for a given block.
pub fn delete_tx_lookup_entries(db: &dyn KeyValueWriter, hashes: &[Hash]) {
    for hash in hashes {
        delete_tx_lookup_entry(db, hash);
    }
}

/// Go `ReadTransaction`: a transaction with its positional metadata (block hash, block
/// number, index in the block).
pub fn read_transaction(db: &dyn Reader, hash: &Hash) -> Option<(Arc<Transaction>, Hash, u64, u64)> {
    let block_number = read_tx_lookup_entry(db, hash)?;
    let block_hash = read_canonical_hash(db, block_number);
    if block_hash == Hash::default() {
        return None;
    }
    let Some(body) = read_body(db, &block_hash, block_number) else {
        eprintln!("ERROR Transaction referenced missing number={block_number} hash={block_hash}");
        return None;
    };
    for (tx_index, tx) in body.transactions.iter().enumerate() {
        if tx.hash() == *hash {
            return Some((tx.clone(), block_hash, block_number, tx_index as u64));
        }
    }
    eprintln!("ERROR Transaction not found number={block_number} hash={block_hash} txhash={hash}");
    None
}

/// Go `ReadReceipt`: a transaction receipt with its positional metadata.
pub fn read_receipt(db: &dyn Reader, hash: &Hash, config: &ChainConfig) -> Option<(Receipt, Hash, u64, u64)> {
    // Retrieve the context of the receipt based on the transaction hash
    let block_number = read_tx_lookup_entry(db, hash)?;
    let block_hash = read_canonical_hash(db, block_number);
    if block_hash == Hash::default() {
        return None;
    }
    // Read all the receipts from the block and return the one with the matching hash
    let receipts = read_receipts(db, &block_hash, block_number, config).unwrap_or_default();
    for (receipt_index, receipt) in receipts.into_iter().enumerate() {
        if receipt.tx_hash == *hash {
            return Some((receipt, block_hash, block_number, receipt_index as u64));
        }
    }
    eprintln!("ERROR Receipt not found number={block_number} hash={block_hash} txhash={hash}");
    None
}

/// Go `ReadBloomBits`: the compressed bloom bit vector of the given section and bit index.
pub fn read_bloom_bits(db: &dyn KeyValueReader, bit: u32, section: u64, head: &Hash) -> crate::Result<Vec<u8>> {
    db.get(&bloom_bits_key(bit, section, head))
}

/// Go `WriteBloomBits`: stores the compressed bloom bits vector of the given section and
/// bit index.
pub fn write_bloom_bits(db: &dyn KeyValueWriter, bit: u32, section: u64, head: &Hash, bits: &[u8]) {
    if let Err(e) = db.put(&bloom_bits_key(bit, section, head), bits) {
        crit("Failed to store bloom bits", &e);
    }
}

/// Go `DeleteBloombits`: removes all compressed bloom bit vectors of the given section
/// range `[from, to)` and bit index.
pub fn delete_bloombits(db: &dyn Database, bit: u32, from: u64, to: u64) {
    let (start, end) = (bloom_bits_key(bit, from, &Hash::default()), bloom_bits_key(bit, to, &Hash::default()));
    let mut it = db.new_iterator(&[], &start);
    while it.next() {
        if it.key() >= &end[..] {
            break;
        }
        if it.key().len() != BLOOM_BITS_PREFIX.len() + 2 + 8 + 32 {
            continue;
        }
        let _ = db.delete(it.key());
    }
    if let Err(e) = it.error() {
        crit("Failed to delete bloom bits", &e);
    }
    it.release();
}
