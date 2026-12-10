//! Port of `core/mps/upgrade_db.go`.

use super::multiple_psr::ManagedState;
use super::{PrivateStateRepository, MultiplePrivateStateRepository};
use crate::privatecache::new_private_cache_provider;
use quorum_common::Hash;
use quorum_ethdb::{rawdb, Database};
use quorum_params::ChainConfig;
use quorum_state::StateDatabase;
use quorum_types::{create_bloom, Block, Header, PrivateStateIdentifier, Receipt};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

/// The chain the upgrade reads from (Go's `chainReader`).
pub trait ChainReader {
    fn config(&self) -> Arc<ChainConfig>;
    fn get_header_by_number(&self, number: u64) -> Option<Arc<Header>>;
    fn get_block(&self, hash: &Hash, number: u64) -> Option<Arc<Block>>;
    fn current_block(&self) -> Arc<Block>;
    fn get_receipts_by_hash(&self, hash: &Hash) -> Option<Vec<Receipt>>;
}

/// UpgradeDB performs the following database operations to enable MPS support
/// 1. Construct and persist Empty Private State with empty accounts
/// 2. Construct and persist trie of root hashes of existing private states
/// 3. Update new mapping: block header root -> trie of private states root
/// 4. Once upgrade is complete update the ChainConfig.isMPS to true
pub fn upgrade_db(db: Arc<dyn Database>, chain: &dyn ChainReader) -> Result<(), String> {
    let current_block_number = chain.current_block().number_u64();
    let genesis_header = chain.get_header_by_number(0).ok_or_else(|| "genesis header not found".to_string())?;

    let private_states_trie_root = rawdb::get_private_states_trie_root(&*db, &genesis_header.root);
    let private_cache_provider = new_private_cache_provider(db.clone(), None, None, false);
    let mps_repo = MultiplePrivateStateRepository::new(db.clone(), StateDatabase::new(db.clone()), private_states_trie_root, private_cache_provider)?;
    let empty_state = mps_repo.default_state()?;
    // pre-populate with dummy one as the state root is derived from block root hash
    mps_repo.set_managed_state(
        PrivateStateIdentifier::default_psi(),
        ManagedState { state_db: None, state_cache: None, private_cache_provider: None, state_root_provider: None },
    );
    for idx in 1..=current_block_number {
        let header = chain.get_header_by_number(idx).ok_or_else(|| format!("header {idx} not found"))?;
        // TODO consider periodic reports instead of logging about each block
        println!("Processing block {} with hash {}", idx, header.hash().hex());
        let block = chain.get_block(&header.hash(), header.number.as_limbs()[0]).ok_or_else(|| format!("block {idx} not found"))?;
        // update Empty Private State
        let mut receipts = chain.get_receipts_by_hash(&header.hash()).unwrap_or_default();
        let mut receipts_updated = false;
        for (tx_idx, tx) in block.transactions().iter().enumerate() {
            if tx.is_private() && tx.to().is_none() {
                // this is a contract creation transaction
                let receipt = receipts[tx_idx].clone();
                let account_address = receipt.contract_address;
                empty_state.create_account(&account_address);
                empty_state.set_nonce(&account_address, 1);

                let mut empty_receipt = Receipt {
                    post_state: receipt.post_state.clone(),
                    status: 1,
                    cumulative_gas_used: receipt.cumulative_gas_used,
                    logs: Vec::new(),
                    tx_hash: receipt.tx_hash,
                    contract_address: receipt.contract_address,
                    gas_used: receipt.gas_used,
                    block_hash: receipt.block_hash,
                    block_number: receipt.block_number,
                    transaction_index: receipt.transaction_index,
                    ..Default::default()
                };
                empty_receipt.bloom = create_bloom(std::slice::from_ref(&empty_receipt));
                let mut ps = BTreeMap::new();
                ps.insert(PrivateStateIdentifier::default_psi(), receipt);
                ps.insert(PrivateStateIdentifier::empty_psi(), empty_receipt.clone());
                empty_receipt.ps_receipts = Some(ps);
                receipts[tx_idx] = empty_receipt;
                receipts_updated = true;
            }
        }
        if receipts_updated {
            let batch = db.new_batch();
            rawdb::write_receipts(&*batch, &block.hash(), block.number_u64(), &receipts);
            batch.write().map_err(|e| e.to_string())?;
        }
        // update trie of private state roots and new mapping with block root hash
        let db2 = db.clone();
        let root = header.root;
        mps_repo.set_state_root_provider(&PrivateStateIdentifier::default_psi(), Rc::new(move |_| Ok(rawdb::get_private_state_root(&*db2, &root))));
        mps_repo.commit_and_write(chain.config().is_eip158(&block.number()), &block)?;
    }
    // update isMPS in the chain config
    let mut config = (*chain.config()).clone();
    config.is_mps = true;
    rawdb::write_chain_config(&*db, &rawdb::read_canonical_hash(&*db, 0), Some(&config));
    println!("MPS DB upgrade finished successfully.");
    Ok(())
}
