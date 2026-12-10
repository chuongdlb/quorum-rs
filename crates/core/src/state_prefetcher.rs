//! Port of `core/state_prefetcher.go`.
//!
//! Differences from Go: `prefetchMpsTransaction` starts one goroutine per managed party and waits
//! for all of them immediately (`p.pend.Wait()`), so nothing else runs meanwhile; the pre-caching
//! has no observable result (the state is thrown away), so the per-party runs happen one after
//! the other on the calling thread instead of on extra threads.

use crate::blockchain::BlockChain;
use crate::evm::{new_evm_block_context, new_evm_tx_context, ChainContext};
use crate::gaspool::GasPool;
use crate::mps::PrivateStateRepository;
use crate::private;
use crate::state_transition::apply_message;
use crate::types::Prefetcher;
use quorum_common::{Address, EncryptedPayloadHash, Hash};
use quorum_consensus::Engine;
use quorum_params::ChainConfig;
use quorum_state::StateDb;
use quorum_types::{make_signer, Block, Header, Transaction};
use quorum_vm::evm::{Evm, InnerApplyFunc, StateHandle};
use quorum_vm::Config as VmConfig;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Weak};

type Repo = Rc<dyn PrivateStateRepository>;

/// StatePrefetcher is a basic Prefetcher, which blindly executes a block on top of an arbitrary
/// state with the goal of prefetching potentially useful state data from disk before the main
/// block processor start executing.
pub struct StatePrefetcher {
    /// Chain configuration options
    config: Arc<ChainConfig>,
    /// Canonical block chain
    bc: Weak<BlockChain>,
    /// Consensus engine used for block rewards
    #[allow(dead_code)]
    engine: Arc<dyn Engine>,
}

/// What the helpers need of the block being prefetched.
#[derive(Clone)]
struct BlockInfo {
    header: Header,
    hash: Hash,
}

#[derive(Clone)]
struct Ctx {
    config: Arc<ChainConfig>,
    bc: Arc<dyn ChainContext>,
}

impl StatePrefetcher {
    /// newStatePrefetcher initialises a new statePrefetcher.
    pub fn new(config: Arc<ChainConfig>, bc: Weak<BlockChain>, engine: Arc<dyn Engine>) -> StatePrefetcher {
        StatePrefetcher { config, bc, engine }
    }
}

impl Prefetcher for StatePrefetcher {
    /// Prefetch processes the state changes according to the Ethereum rules by running the
    /// transaction messages using the statedb, but any changes are discarded. The only goal is
    /// to pre-cache transaction signatures and state trie nodes.
    /// Quorum: Add privateStateDb argument
    fn prefetch(&self, block: &Block, statedb: &Rc<StateDb>, private_state_repo: &Repo, cfg: VmConfig, interrupt: &Arc<AtomicU32>) {
        let bc: Arc<BlockChain> = match self.bc.upgrade() {
            Some(bc) => bc,
            None => return,
        };
        let ctx = Ctx { config: self.config.clone(), bc };
        let info = BlockInfo { header: block.header(), hash: block.hash() };
        let mut gaspool = GasPool::default();
        gaspool.add_gas(block.gas_limit());
        // Iterate over and process the individual transactions
        let byzantium = self.config.is_byzantium(&block.number());
        for (i, tx) in block.transactions().iter().enumerate() {
            // If block precaching was interrupted, abort
            if interrupt.load(Ordering::SeqCst) == 1 {
                return;
            }

            // Quorum
            if tx.is_private() && private_state_repo.is_mps() {
                prefetch_mps_transaction(&ctx, &info, tx, i, Rc::new(statedb.copy()), private_state_repo, &cfg, interrupt);
            }
            let private_state_db = match private_state_repo.default_state() {
                Ok(db) => db,
                Err(_) => return,
            };
            private_state_db.prepare(tx.hash(), info.hash, i);
            // End Quorum

            // Block precaching permitted to continue, execute the transaction
            statedb.prepare(tx.hash(), info.hash, i);

            let inner_apply = create_inner_apply(&ctx, &info, tx.clone(), i, statedb.clone(), private_state_repo.clone(), cfg.clone(), interrupt.clone(), private_state_db.clone());

            // Quorum: Add privateStateDb argument
            if precache_transaction(&ctx, None, &mut gaspool, statedb, &private_state_db, &info.header, tx, &cfg, Some(inner_apply)).is_err() {
                return; // Ugh, something went horribly wrong, bail out
            }
            // If we're pre-byzantium, pre-load trie nodes for the intermediate root
            if !byzantium {
                statedb.intermediate_root(true);
            }
        }
        // If were post-byzantium, pre-load trie nodes for the final root hash
        if byzantium {
            statedb.intermediate_root(true);
        }
    }
}

/// precacheTransaction attempts to apply a transaction to the given state database and uses the
/// input parameters for its environment. The goal is not to execute the transaction
/// successfully, rather to warm up touched data slots.
/// Quorum: Add privateStateDb and isMPS arguments
#[allow(clippy::too_many_arguments)]
fn precache_transaction(
    ctx: &Ctx,
    author: Option<&Address>,
    gaspool: &mut GasPool,
    statedb: &Rc<StateDb>,
    private_state_db: &Rc<StateDb>,
    header: &Header,
    tx: &Arc<Transaction>,
    cfg: &VmConfig,
    inner_apply: Option<InnerApplyFunc>,
) -> Result<(), crate::error::Error> {
    // Convert the transaction into an executable message and pre-cache its sender
    let signer = make_signer(&ctx.config, &header.number);
    let msg = tx.as_message(&*signer).map_err(|e| crate::error::Error::Other(e.to_string()))?;
    // Quorum
    // Create the EVM and execute the transaction
    let context = new_evm_block_context(header, Some(ctx.bc.clone()), author);
    let tx_context = new_evm_tx_context(&msg);

    let public: StateHandle = statedb.clone();
    let mut evm = if tx.is_private() {
        let private: StateHandle = private_state_db.clone();
        Evm::new(context, tx_context, public, private, ctx.config.clone(), cfg.clone())
    } else {
        Evm::new(context, tx_context, public.clone(), public, ctx.config.clone(), cfg.clone())
    };
    // End Quorum
    evm.set_current_tx(Some(tx.clone())); // Quorum
    evm.inner_apply = inner_apply;
    // Add addresses to access list if applicable
    apply_message(&mut evm, &msg, gaspool).map(|_| ())
}

/// Quorum
#[allow(clippy::too_many_arguments)]
fn prefetch_mps_transaction(ctx: &Ctx, block: &BlockInfo, tx: &Arc<Transaction>, tx_index: usize, statedb: Rc<StateDb>, private_state_repo: &Repo, cfg: &VmConfig, interrupt: &Arc<AtomicU32>) {
    let byzantium = ctx.config.is_byzantium(&block.header.number);
    // Block precaching permitted to continue, execute the transaction
    let received = match private::receive(&EncryptedPayloadHash::from_bytes(tx.data())) {
        Ok(r) => r,
        Err(_) => return,
    };
    for managed_party in &received.managed_parties {
        if interrupt.load(Ordering::SeqCst) == 1 {
            return;
        }
        let ps_metadata = match ctx.bc.private_state_manager().resolve_for_managed_party(managed_party) {
            Ok(m) => m,
            Err(_) => continue,
        };

        let private_state_db = match private_state_repo.state_psi(&ps_metadata.id) {
            Ok(db) => db,
            Err(_) => continue,
        };

        let inner_apply = create_inner_apply(ctx, block, tx.clone(), tx_index, statedb.clone(), private_state_repo.clone(), cfg.clone(), interrupt.clone(), private_state_db.clone());

        private_state_db.prepare(tx.hash(), block.hash, tx_index);
        let mut gp = GasPool::default();
        gp.add_gas(tx.gas()); // TODO ricardolyn: which gas: block or Tx?
        if precache_transaction(ctx, None, &mut gp, &statedb, &private_state_db, &block.header, tx, cfg, Some(inner_apply)).is_err() {
            continue;
        }
        // If we're pre-byzantium, pre-load trie nodes for the intermediate root
        if !byzantium {
            private_state_db.intermediate_root(true);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn create_inner_apply(
    ctx: &Ctx,
    block: &BlockInfo,
    tx: Arc<Transaction>,
    tx_index: usize,
    statedb: Rc<StateDb>,
    private_state_repo: Repo,
    cfg: VmConfig,
    interrupt: Arc<AtomicU32>,
    private_state_db: Rc<StateDb>,
) -> InnerApplyFunc {
    let (ctx, block) = (ctx.clone(), block.clone());
    Rc::new(move |_evm: &mut Evm, inner_tx: &Transaction| {
        if !tx.is_privacy_marker() {
            Ok(())
        } else if inner_tx.is_private() && private_state_repo.is_mps() {
            let inner = Arc::new(inner_tx.clone());
            prefetch_mps_transaction(&ctx, &block, &inner, tx_index, Rc::new(statedb.copy()), &private_state_repo, &cfg, &interrupt);
            Ok(())
        } else {
            let inner = Arc::new(inner_tx.clone());
            let mut gp = GasPool::default();
            gp.add_gas(inner.gas());
            precache_transaction(&ctx, None, &mut gp, &statedb, &private_state_db, &block.header, &inner, &cfg, None).map_err(|e| e.to_string())
        }
    })
}
