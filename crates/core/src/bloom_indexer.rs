//! Port of `core/bloom_indexer.go`.

use crate::bloombits::Generator;
use crate::chain_indexer::{ChainIndexer, ChainIndexerBackend, Context};
use quorum_common::bitutil::compress_bytes;
use quorum_common::Hash;
use quorum_ethdb::rawdb::{self, new_table, BLOOM_BITS_INDEX_PREFIX};
use quorum_ethdb::Database;
use quorum_types::{Header, BLOOM_BIT_LENGTH};
use std::sync::Arc;
use std::time::Duration;

/// bloomThrottling is the time to wait between processing two consecutive index sections. It's
/// useful during chain upgrades to prevent disk overload.
pub const BLOOM_THROTTLING: Duration = Duration::from_millis(100);

/// BloomIndexer implements a core.ChainIndexer, building up a rotated bloom bits index for the
/// Ethereum header bloom filters, permitting blazing fast filtering.
pub struct BloomIndexer {
    /// section size to generate bloombits for
    size: u64,
    /// database instance to write index data and metadata into
    db: Arc<dyn Database>,
    /// generator to rotate the bloom bits crating the bloom index
    gen: Option<Generator>,
    /// Section is the section number being processed currently
    section: u64,
    /// Head is the hash of the last header processed
    head: Hash,
}

/// NewBloomIndexer returns a chain indexer that generates bloom bits data for the canonical
/// chain for fast logs filtering.
pub fn new_bloom_indexer(db: Arc<dyn Database>, size: u64, confirms: u64) -> Arc<ChainIndexer> {
    let backend = BloomIndexer { db: db.clone(), size, gen: None, section: 0, head: Hash::ZERO };
    let table: Arc<dyn Database> = Arc::new(new_table(db.clone(), std::str::from_utf8(BLOOM_BITS_INDEX_PREFIX).unwrap()));

    ChainIndexer::new(db, table, Box::new(backend), size, confirms, BLOOM_THROTTLING, "bloombits")
}

/// Creates and starts the bloom indexer of a node: Go builds it with
/// `core.NewBloomIndexer(chainDb, params.BloomBitsBlocks, params.BloomConfirms)` in
/// `eth/backend.go:191` and starts it with `eth.bloomIndexer.Start(eth.blockchain)` at `:280`
/// (after the genesis setup and the rewind of an incompatible config, before the transaction
/// pool), closes it first in `Ethereum.Stop` (`eth/backend.go:842`, `bloomIndexer.Close()`) and
/// reports its section count through `EthAPIBackend.BloomStatus`. The catch-up of the sections
/// that are missing runs in the background threads of the indexer; nothing waits for it.
pub fn start_bloom_indexer(db: Arc<dyn Database>, chain: &dyn crate::chain_indexer::ChainIndexerChain) -> Arc<ChainIndexer> {
    let indexer = new_bloom_indexer(db, quorum_params::BLOOM_BITS_BLOCKS, quorum_params::BLOOM_CONFIRMS);
    indexer.start(chain);
    indexer
}

impl ChainIndexerBackend for BloomIndexer {
    /// Reset implements core.ChainIndexerBackend, starting a new bloombits index section.
    fn reset(&mut self, _ctx: &Context, section: u64, _last_section_head: Hash) -> Result<(), String> {
        let gen = Generator::new(self.size as usize);
        self.section = section;
        self.head = Hash::ZERO;
        match gen {
            Ok(g) => {
                self.gen = Some(g);
                Ok(())
            }
            Err(e) => {
                self.gen = None;
                Err(e.to_string())
            }
        }
    }

    /// Process implements core.ChainIndexerBackend, executes an Or operation on header.bloom
    /// and private bloom (header.bloom | private bloom) and adds to index
    fn process(&mut self, _ctx: &Context, header: &Header) -> Result<(), String> {
        let mut public_bloom = header.bloom;
        let private_bloom = rawdb::get_private_block_bloom(&*self.db, header.number.as_limbs()[0]);
        public_bloom.or_bloom(&private_bloom.0);

        if let Some(gen) = &mut self.gen {
            let _ = gen.add_bloom((header.number.as_limbs()[0] - self.section * self.size) as usize, &public_bloom);
        }
        self.head = header.hash();
        Ok(())
    }

    /// Commit implements core.ChainIndexerBackend, finalizing the bloom section and writing it
    /// out into the database.
    fn commit(&mut self) -> Result<(), String> {
        let mut batch = self.db.new_batch();
        let gen = self.gen.as_ref().ok_or("bloom not fully generated yet")?;
        for i in 0..BLOOM_BIT_LENGTH {
            let bits = gen.bitset(i).map_err(|e| e.to_string())?;
            rawdb::write_bloom_bits(&*batch, i as u32, self.section, &self.head, &compress_bytes(bits));
        }
        batch.write().map_err(|e| e.to_string())
    }

    /// Prune returns an empty error since we don't support pruning here.
    fn prune(&mut self, _threshold: u64) -> Result<(), String> {
        Ok(())
    }
}

#[cfg(test)]
#[path = "bloom_indexer_tests.rs"]
mod tests;
