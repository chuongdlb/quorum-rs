//! Port of `tests/block_test_util.go`: runs the blockchain tests of ethereum/tests.

use crate::init::{forks, UnsupportedForkError};
use crate::state_test_util::{field, hex_bytes, hex_or_dec256, hex_or_dec64, str_of};
use quorum_common::{Address, Hash, U256};
use quorum_consensus::ethash::Ethash;
use quorum_consensus::Engine;
use quorum_core::blockchain::{BlockChain, CacheConfig};
use quorum_core::genesis::{alloc_from_value, Genesis, GenesisAlloc};
use quorum_ethdb::rawdb;
use quorum_params::ChainConfig;
use quorum_state::StateDb;
use quorum_types::{Block, BlockNonce, Bloom, Header};
use quorum_vm::interpreter::Config as VmConfig;
use serde_json::Value;
use std::sync::Arc;

/// A BlockTest checks handling of entire blocks.
#[derive(Debug)]
pub struct BlockTest {
    json: BtJson,
}

#[derive(Debug)]
struct BtJson {
    blocks: Vec<BtBlock>,
    genesis: BtHeader,
    pre: GenesisAlloc,
    post: GenesisAlloc,
    best_block: Hash,
    network: String,
    seal_engine: String,
}

#[derive(Debug)]
struct BtBlock {
    block_header: Option<BtHeader>,
    rlp: String,
    #[allow(dead_code)]
    uncle_headers: Vec<BtHeader>,
}

#[derive(Clone, Debug, Default)]
struct BtHeader {
    bloom: Bloom,
    coinbase: Address,
    mix_hash: Hash,
    nonce: BlockNonce,
    number: U256,
    hash: Hash,
    parent_hash: Hash,
    receipt_trie: Hash,
    state_root: Hash,
    transactions_trie: Hash,
    uncle_hash: Hash,
    extra_data: Vec<u8>,
    difficulty: U256,
    gas_limit: u64,
    gas_used: u64,
    timestamp: u64,
}

fn fixed<const N: usize>(o: &serde_json::Map<String, Value>, name: &str) -> Result<[u8; N], String> {
    let v = field(o, name).ok_or_else(|| format!("missing required field '{name}' for btHeader"))?;
    let b = hex_bytes(v, name)?;
    if b.len() != N {
        return Err(format!("hex string has length {}, want {} for {name}", b.len() * 2, N * 2));
    }
    let mut out = [0u8; N];
    out.copy_from_slice(&b);
    Ok(out)
}

fn header_from(v: &Value) -> Result<BtHeader, String> {
    let o = v.as_object().ok_or("json: cannot unmarshal non-object into tests.btHeader")?;
    let num = |name: &str| -> Result<U256, String> {
        hex_or_dec256(field(o, name).ok_or_else(|| format!("missing required field '{name}' for btHeader"))?, name)
    };
    let n64 = |name: &str| -> Result<u64, String> {
        hex_or_dec64(field(o, name).ok_or_else(|| format!("missing required field '{name}' for btHeader"))?, name)
    };
    Ok(BtHeader {
        bloom: Bloom(fixed::<256>(o, "bloom")?),
        coinbase: Address::from_slice(&fixed::<20>(o, "coinbase")?),
        mix_hash: Hash::from_slice(&fixed::<32>(o, "mixHash")?),
        nonce: BlockNonce(fixed::<8>(o, "nonce")?),
        number: num("number")?,
        hash: Hash::from_slice(&fixed::<32>(o, "hash")?),
        parent_hash: Hash::from_slice(&fixed::<32>(o, "parentHash")?),
        receipt_trie: Hash::from_slice(&fixed::<32>(o, "receiptTrie")?),
        state_root: Hash::from_slice(&fixed::<32>(o, "stateRoot")?),
        transactions_trie: Hash::from_slice(&fixed::<32>(o, "transactionsTrie")?),
        uncle_hash: Hash::from_slice(&fixed::<32>(o, "uncleHash")?),
        extra_data: hex_bytes(field(o, "extraData").ok_or("missing required field 'extraData' for btHeader")?, "extraData")?,
        difficulty: num("difficulty")?,
        gas_limit: n64("gasLimit")?,
        gas_used: n64("gasUsed")?,
        timestamp: n64("timestamp")?,
    })
}

impl BlockTest {
    /// Go `(*BlockTest).UnmarshalJSON`.
    pub fn from_value(v: &Value) -> Result<BlockTest, String> {
        let o = v.as_object().ok_or("json: cannot unmarshal non-object into tests.BlockTest")?;
        let mut blocks = Vec::new();
        if let Some(Value::Array(bs)) = field(o, "blocks") {
            for b in bs {
                let bo = b.as_object().ok_or("json: cannot unmarshal non-object into tests.btBlock")?;
                let block_header = match field(bo, "blockHeader") {
                    Some(h) => Some(header_from(h)?),
                    None => None,
                };
                let rlp = match field(bo, "rlp") {
                    Some(r) => str_of(r, "tests.btBlock.rlp")?.to_string(),
                    None => String::new(),
                };
                let mut uncle_headers = Vec::new();
                if let Some(Value::Array(us)) = field(bo, "uncleHeaders") {
                    for u in us {
                        uncle_headers.push(header_from(u)?);
                    }
                }
                blocks.push(BtBlock { block_header, rlp, uncle_headers });
            }
        }
        let genesis = header_from(field(o, "genesisBlockHeader").ok_or("missing genesisBlockHeader")?)?;
        let pre = match field(o, "pre") {
            Some(p) => alloc_from_value(p)?,
            None => GenesisAlloc::new(),
        };
        let post = match field(o, "postState") {
            Some(p) => alloc_from_value(p)?,
            None => GenesisAlloc::new(),
        };
        let best_block = match field(o, "lastblockhash") {
            Some(h) => {
                let b = hex_bytes(&Value::String(format!("0x{}", h.as_str().unwrap_or("").trim_start_matches("0x"))), "lastblockhash")?;
                Hash::from_slice(&b)
            }
            None => Hash::ZERO,
        };
        let network = field(o, "network").and_then(|n| n.as_str()).unwrap_or("").to_string();
        let seal_engine = field(o, "sealEngine").and_then(|n| n.as_str()).unwrap_or("").to_string();
        Ok(BlockTest { json: BtJson { blocks, genesis, pre, post, best_block, network, seal_engine } })
    }

    /// Run executes the test: import the blocks and compare the outcome. With `snapshotter` the
    /// chain keeps a snapshot tree which is verified against the trie at the end.
    pub fn run(&self, snapshotter: bool) -> Result<(), String> {
        let config: ChainConfig = match forks(&self.json.network) {
            Some(c) => c,
            None => return Err(UnsupportedForkError { name: self.json.network.clone() }.to_string()),
        };
        let config = Arc::new(config);

        // import pre accounts & construct test genesis block & state root
        let db = rawdb::new_memory_database();
        let gblock = self.genesis((*config).clone()).commit(&db).map_err(|e| e.to_string())?;
        if gblock.hash() != self.json.genesis.hash {
            return Err(format!(
                "genesis block hash doesn't match test: computed={}, test={}",
                hex::encode(&gblock.hash().0[..6]),
                hex::encode(&self.json.genesis.hash.0[..6])
            ));
        }
        if gblock.root() != self.json.genesis.state_root {
            return Err(format!(
                "genesis block state root does not match test: computed={}, test={}",
                hex::encode(&gblock.root().0[..6]),
                hex::encode(&self.json.genesis.state_root.0[..6])
            ));
        }
        let engine: Arc<dyn Engine> = if self.json.seal_engine == "NoProof" { Ethash::new_faker() } else { Ethash::new_shared() };
        // `&core.CacheConfig{TrieCleanLimit: 0}`: every other limit is zero too.
        let mut cache = CacheConfig {
            trie_clean_limit: 0,
            trie_clean_journal: String::new(),
            trie_clean_rejournal: std::time::Duration::ZERO,
            trie_clean_no_prefetch: false,
            trie_dirty_limit: 0,
            trie_dirty_disabled: false,
            trie_time_limit: std::time::Duration::ZERO,
            snapshot_limit: 0,
            preimages: false,
            snapshot_wait: false,
            persist_head_state: false,
        };
        if snapshotter {
            cache.snapshot_limit = 1;
            cache.snapshot_wait = true;
        }
        let chain = BlockChain::new(db, Some(cache), config, engine, VmConfig::default(), None, None, None).map_err(|e| e.to_string())?;
        struct Stop(Arc<BlockChain>);
        impl Drop for Stop {
            fn drop(&mut self) {
                self.0.stop();
            }
        }
        let chain = Stop(chain);
        let chain = &chain.0;

        let valid_blocks = self.insert_blocks(chain)?;
        let cmlast = chain.current_block().hash();
        if self.json.best_block != cmlast {
            return Err(format!("last block hash validation mismatch: want: {}, have: {}", hex::encode(self.json.best_block.0), hex::encode(cmlast.0)));
        }
        let (new_db, _) = chain.state().map_err(|e| e.to_string())?;
        self.validate_post_state(&new_db).map_err(|e| format!("post state validation failed: {e}"))?;
        // Cross-check the snapshot-to-hash against the trie hash
        if snapshotter {
            chain.snapshots().ok_or("snapshot tree missing")?.verify(&chain.current_block().root()).map_err(|e| e.to_string())?;
        }
        self.validate_imported_headers(chain, &valid_blocks)
    }

    fn genesis(&self, config: ChainConfig) -> Genesis {
        Genesis {
            config: Some(config),
            nonce: self.json.genesis.nonce.uint64(),
            timestamp: self.json.genesis.timestamp,
            parent_hash: self.json.genesis.parent_hash,
            extra_data: self.json.genesis.extra_data.clone(),
            gas_limit: self.json.genesis.gas_limit,
            gas_used: self.json.genesis.gas_used,
            difficulty: Some(self.json.genesis.difficulty),
            mixhash: self.json.genesis.mix_hash,
            coinbase: self.json.genesis.coinbase,
            alloc: self.json.pre.clone(),
            number: 0,
        }
    }

    // See https://github.com/ethereum/tests/wiki/Blockchain-Tests-II
    //
    // Whether a block is valid or not is a bit subtle, it's defined by presence of blockHeader,
    // transactions and uncleHeaders fields. If they are missing, the block is invalid and we must
    // verify that we do not accept it.
    //
    // Since some tests mix valid and invalid blocks we need to check this for every block.
    //
    // If a block is invalid it does not necessarily fail the test, if it's invalidness is
    // expected we are expected to ignore it and continue processing and then validate the post
    // state.
    fn insert_blocks(&self, blockchain: &Arc<BlockChain>) -> Result<Vec<&BtBlock>, String> {
        let mut valid_blocks = Vec::new();
        // insert the test blocks, which will execute all transactions
        for b in &self.json.blocks {
            let cb = match b.decode() {
                Ok(cb) => cb,
                Err(e) => {
                    if b.block_header.is_none() {
                        continue; // OK - block is supposed to be invalid, continue with next block
                    }
                    return Err(format!("block RLP decoding failed when expected to succeed: {e}"));
                }
            };
            // RLP decoding worked, try to insert into chain:
            let cb = Arc::new(cb);
            let (_, r) = blockchain.insert_chain(std::slice::from_ref(&cb));
            if let Err(e) = r {
                if b.block_header.is_none() {
                    continue; // OK - block is supposed to be invalid, continue with next block
                }
                return Err(format!("block #{} insertion into chain failed: {}", cb.number_u64(), e));
            }
            let bh = match &b.block_header {
                Some(h) => h,
                None => return Err("block insertion should have failed".to_string()),
            };

            // validate RLP decoding by checking all values against test file JSON
            validate_header(bh, cb.header_ref()).map_err(|e| format!("deserialised block header validation failed: {e}"))?;
            valid_blocks.push(b);
        }
        Ok(valid_blocks)
    }

    fn validate_post_state(&self, statedb: &StateDb) -> Result<(), String> {
        // validate post state accounts in test file against what we have in state db
        for (addr, acct) in &self.json.post {
            // address is indirectly verified by the other fields, as it's the db key
            let code2 = statedb.get_code(addr);
            let balance2 = statedb.get_balance(addr);
            let nonce2 = statedb.get_nonce(addr);
            if *code2 != acct.code {
                return Err(format!("account code mismatch for addr: {} want: {:?} have: {}", addr.hex(), acct.code, hex::encode(&*code2)));
            }
            if balance2 != acct.balance {
                return Err(format!("account balance mismatch for addr: {}, want: {}, have: {}", addr.hex(), acct.balance, balance2));
            }
            if nonce2 != acct.nonce {
                return Err(format!("account nonce mismatch for addr: {} want: {} have: {}", addr.hex(), acct.nonce, nonce2));
            }
        }
        Ok(())
    }

    fn validate_imported_headers(&self, cm: &Arc<BlockChain>, valid_blocks: &[&BtBlock]) -> Result<(), String> {
        // to get constant lookup when verifying block headers by hash (some tests have many blocks)
        let mut bmap = std::collections::HashMap::with_capacity(self.json.blocks.len());
        for b in valid_blocks {
            bmap.insert(b.block_header.as_ref().unwrap().hash, *b);
        }
        // iterate over blocks backwards from HEAD and validate imported headers vs test file.
        // some tests have reorgs, and we import block-by-block, so we can only validate imported
        // headers after all blocks have been processed by BlockChain, as they may not be part of
        // the longest chain until last block is imported.
        let mut b = Some(cm.current_block());
        while let Some(blk) = b {
            if blk.number_u64() == 0 {
                break;
            }
            let want = bmap.get(&blk.hash()).and_then(|bb| bb.block_header.as_ref()).ok_or_else(|| "imported block not in the test".to_string())?;
            validate_header(want, blk.header_ref()).map_err(|e| format!("imported block header validation failed: {e}"))?;
            b = cm.get_block_by_hash(&blk.parent_hash());
        }
        Ok(())
    }
}

fn validate_header(h: &BtHeader, h2: &Header) -> Result<(), String> {
    if h.bloom != h2.bloom {
        return Err(format!("bloom: want: {} have: {}", hex::encode(h.bloom.0), hex::encode(h2.bloom.0)));
    }
    if h.coinbase != h2.coinbase {
        return Err(format!("coinbase: want: {} have: {}", hex::encode(h.coinbase.0), hex::encode(h2.coinbase.0)));
    }
    if h.mix_hash != h2.mix_digest {
        return Err(format!("MixHash: want: {} have: {}", hex::encode(h.mix_hash.0), hex::encode(h2.mix_digest.0)));
    }
    if h.nonce != h2.nonce {
        return Err(format!("nonce: want: {} have: {}", hex::encode(h.nonce.0), hex::encode(h2.nonce.0)));
    }
    if h.number != h2.number {
        return Err(format!("number: want: {} have: {}", h.number, h2.number));
    }
    if h.parent_hash != h2.parent_hash {
        return Err(format!("parent hash: want: {} have: {}", hex::encode(h.parent_hash.0), hex::encode(h2.parent_hash.0)));
    }
    if h.receipt_trie != h2.receipt_hash {
        return Err(format!("receipt hash: want: {} have: {}", hex::encode(h.receipt_trie.0), hex::encode(h2.receipt_hash.0)));
    }
    if h.transactions_trie != h2.tx_hash {
        return Err(format!("tx hash: want: {} have: {}", hex::encode(h.transactions_trie.0), hex::encode(h2.tx_hash.0)));
    }
    if h.state_root != h2.root {
        return Err(format!("state hash: want: {} have: {}", hex::encode(h.state_root.0), hex::encode(h2.root.0)));
    }
    if h.uncle_hash != h2.uncle_hash {
        return Err(format!("uncle hash: want: {} have: {}", hex::encode(h.uncle_hash.0), hex::encode(h2.uncle_hash.0)));
    }
    if h.extra_data != h2.extra {
        return Err(format!("extra data: want: {} have: {}", hex::encode(&h.extra_data), hex::encode(&h2.extra)));
    }
    if h.difficulty != h2.difficulty {
        return Err(format!("difficulty: want: {} have: {}", h.difficulty, h2.difficulty));
    }
    if h.gas_limit != h2.gas_limit {
        return Err(format!("gasLimit: want: {} have: {}", h.gas_limit, h2.gas_limit));
    }
    if h.gas_used != h2.gas_used {
        return Err(format!("gasUsed: want: {} have: {}", h.gas_used, h2.gas_used));
    }
    if h.timestamp != h2.time {
        return Err(format!("timestamp: want: {} have: {}", h.timestamp, h2.time));
    }
    Ok(())
}

impl BtBlock {
    fn decode(&self) -> Result<Block, String> {
        let data = quorum_common::hexutil::decode(&self.rlp).map_err(|e| e.to_string())?;
        quorum_rlp::decode::<Block>(&data).map_err(|e| e.to_string())
    }
}
