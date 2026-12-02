//! Port of `core/block_validator.go`.

use crate::blockchain::BlockChain;
use crate::error::Error;
use crate::types::Validator;
use quorum_params::{ChainConfig, GAS_LIMIT_BOUND_DIVISOR};
use quorum_state::StateDb;
use quorum_trie::StackTrie;
use quorum_types::{calc_uncle_hash, create_bloom, derive_sha, Block, Receipt};
use std::sync::{Arc, Weak};

/// BlockValidator is responsible for validating block headers, uncles and processed state.
///
/// BlockValidator implements Validator.
pub struct BlockValidator {
    /// Chain configuration options
    config: Arc<ChainConfig>,
    /// Canonical block chain
    bc: Weak<BlockChain>,
}

impl BlockValidator {
    /// NewBlockValidator returns a new block validator which is safe for re-use
    pub fn new(config: Arc<ChainConfig>, blockchain: Weak<BlockChain>) -> BlockValidator {
        BlockValidator { config, bc: blockchain }
    }

    fn bc(&self) -> Arc<BlockChain> {
        self.bc.upgrade().expect("blockchain dropped while its validator is in use")
    }
}

impl Validator for BlockValidator {
    /// ValidateBody validates the given block's uncles and verifies the block header's
    /// transaction and uncle roots. The headers are assumed to be already validated at this point.
    fn validate_body(&self, block: &Block) -> Result<(), Error> {
        let bc = self.bc();
        // Check whether the block's known, and if not, that it's linkable
        if bc.has_block_and_state(&block.hash(), block.number_u64()) {
            return Err(Error::KnownBlock);
        }
        // Header validity is known at this point, check the uncles and transactions
        let header = block.header_ref();
        bc.engine().verify_uncles(&*bc, block)?;
        let hash = calc_uncle_hash(block.uncles());
        if hash != header.uncle_hash {
            return Err(Error::Other(format!("uncle root hash mismatch: have {:x}, want {:x}", hash, header.uncle_hash)));
        }
        let hash = derive_sha(block.transactions(), &mut StackTrie::new(None));
        if hash != header.tx_hash {
            return Err(Error::Other(format!("transaction root hash mismatch: have {:x}, want {:x}", hash, header.tx_hash)));
        }
        if !bc.has_block_and_state(&block.parent_hash(), block.number_u64().wrapping_sub(1)) {
            if !bc.has_block(&block.parent_hash(), block.number_u64().wrapping_sub(1)) {
                return Err(quorum_consensus::Error::UnknownAncestor.into());
            }
            return Err(quorum_consensus::Error::PrunedAncestor.into());
        }
        Ok(())
    }

    /// ValidateState validates the various changes that happen after a state transition, such as
    /// amount of used gas, the receipt roots and the state root itself.
    ///
    /// For quorum it also verifies if the canonical hash in the blocks state points to a valid
    /// parent hash.
    fn validate_state(&self, block: &Block, statedb: &StateDb, receipts: &[Receipt], used_gas: u64) -> Result<(), Error> {
        let header = block.header_ref();
        if block.gas_used() != used_gas {
            return Err(Error::Other(format!("invalid gas used (remote: {} local: {})", block.gas_used(), used_gas)));
        }
        // Validate the received block's bloom with the one derived from the generated receipts.
        // For valid blocks this should always validate to true.
        let rbloom = create_bloom(receipts);
        if rbloom != header.bloom {
            return Err(Error::Other(format!("invalid bloom (remote: {}  local: {})", hex::encode(header.bloom.0), hex::encode(rbloom.0))));
        }
        // Tre receipt Trie's root (R = (Tr [[H1, R1], ... [Hn, Rn]]))
        let receipt_sha = derive_sha(receipts, &mut StackTrie::new(None));
        if receipt_sha != header.receipt_hash {
            return Err(Error::Other(format!("invalid receipt root hash (remote: {:x} local: {:x})", header.receipt_hash, receipt_sha)));
        }
        // Validate the state root against the received state root and throw an error if they
        // don't match.
        let root = statedb.intermediate_root(self.config.is_eip158(&header.number));
        if header.root != root {
            return Err(Error::Other(format!("invalid merkle root (remote: {:x} local: {:x})", header.root, root)));
        }
        Ok(())
    }
}

/// CalcGasLimit computes the gas limit of the next block after parent. It aims to keep the
/// baseline gas above the provided floor, and increase it towards the ceil if the blocks are
/// full. If the ceil is exceeded, it will always decrease the gas allowance.
pub fn calc_gas_limit(parent: &Block, min_gas_limit: u64, gas_floor: u64, gas_ceil: u64) -> u64 {
    // contrib = (parentGasUsed * 3 / 2) / 4096
    let contrib = (parent.gas_used() + parent.gas_used() / 2) / GAS_LIMIT_BOUND_DIVISOR;

    // decay = parentGasLimit / 4096 -1
    let decay = parent.gas_limit() / GAS_LIMIT_BOUND_DIVISOR - 1;

    // strategy: gasLimit of block-to-mine is set based on parent's gasUsed value. if
    // parentGasUsed > parentGasLimit * (2/3) then we increase it, otherwise lower it (or leave it
    // unchanged if it's right at that usage) the amount increased/decreased depends on how far
    // away from parentGasLimit * (2/3) parentGasUsed is.
    let mut limit = parent.gas_limit() - decay + contrib;
    if limit < min_gas_limit {
        limit = min_gas_limit;
    }
    // If we're outside our allowed gas range, we try to hone towards them
    if limit < gas_floor {
        limit = parent.gas_limit() + decay;
        if limit > gas_floor {
            limit = gas_floor;
        }
    } else if limit > gas_ceil {
        limit = parent.gas_limit() - decay;
        if limit < gas_ceil {
            limit = gas_ceil;
        }
    }
    limit
}
