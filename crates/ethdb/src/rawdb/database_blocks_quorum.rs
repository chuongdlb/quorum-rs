//! The block-typed part of `core/rawdb/database_quorum.go`: the private block bloom.

use quorum_types::{flatten, Bloom, Receipt};

use super::quorum::private_bloom_key;
use crate::{KeyValueReader, KeyValueWriter, Result};

/// Go `WritePrivateBlockBloom`: creates a bloom filter for the given receipts (the private
/// receipts flattened with all their per-PSI receipts) and saves it to the database with
/// the number given as identifier (i.e. block number).
pub fn write_private_block_bloom(db: &dyn KeyValueWriter, number: u64, receipts: &[Receipt]) -> Result<()> {
    let mut rbloom = Bloom::default();
    for r in flatten(receipts) {
        rbloom.add_logs(&r.logs);
    }
    db.put(&private_bloom_key(number), rbloom.as_bytes())
}

/// Go `GetPrivateBlockBloom`: the private bloom associated with the given number (the empty
/// bloom if none is stored).
pub fn get_private_block_bloom(db: &dyn KeyValueReader, number: u64) -> Bloom {
    let data = db.get(&private_bloom_key(number)).unwrap_or_default();
    if data.is_empty() {
        return Bloom::default();
    }
    Bloom::from_bytes(&data)
}
