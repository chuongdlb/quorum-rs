//! Port of `core/state_processor.go`.

use crate::blockchain::BlockChain;
use crate::error::Error;
use crate::evm::{new_evm_block_context, new_evm_tx_context, ChainContext};
use crate::gaspool::GasPool;
use crate::mps::PrivateStateRepository;
use crate::permission;
use crate::private;
use crate::state_transition::apply_message;
use crate::types::{ProcessResult, Processor};
use quorum_common::{Address, EncryptedPayloadHash, U256};
use quorum_consensus::{misc, Engine};
use quorum_crypto::create_address;
use quorum_params::ChainConfig;
use quorum_state::StateDb;
use quorum_types::{create_bloom, make_signer, Header, Log, PrivateStateIdentifier, Receipt, Transaction, RECEIPT_STATUS_FAILED, RECEIPT_STATUS_SUCCESSFUL};
use quorum_vm::evm::{Evm, InnerApplyFunc, StateHandle};
use quorum_vm::Config as VmConfig;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::{Arc, Weak};

/// StateProcessor is a basic Processor, which takes care of transitioning state from one point
/// to another.
///
/// StateProcessor implements Processor.
pub struct StateProcessor {
    /// Chain configuration options
    config: Arc<ChainConfig>,
    /// Canonical block chain
    bc: Weak<BlockChain>,
    /// Consensus engine used for block rewards
    engine: Arc<dyn Engine>,
}

impl StateProcessor {
    /// NewStateProcessor initialises a new StateProcessor.
    pub fn new(config: Arc<ChainConfig>, bc: Weak<BlockChain>, engine: Arc<dyn Engine>) -> StateProcessor {
        StateProcessor { config, bc, engine }
    }
}

type Repo = Rc<dyn PrivateStateRepository>;

fn tx_err(i: usize, tx: &Transaction, e: Error) -> Error {
    // fmt.Errorf("could not apply tx %d [%v]: %w", i, tx.Hash().Hex(), err)
    Error::prefixed(format!("could not apply tx {} [{}]", i, tx.hash().hex()), e)
}

impl Processor for StateProcessor {
    /// Process processes the state changes according to the Ethereum rules by running the
    /// transaction messages using the statedb and applying any rewards to both the processor
    /// (coinbase) and any included uncles.
    ///
    /// Process returns the receipts and logs accumulated during the process and returns the
    /// amount of gas that was used in the process. If any of the transactions failed to execute
    /// due to insufficient gas it will return an error.
    ///
    /// Quorum: Private transactions are handled for the following:
    ///
    /// 1. On original single private state (SPS) design
    /// 2. On multiple private states (MPS) design
    /// 3. Contract extension callback (p.bc.CheckAndSetPrivateState)
    fn process(&self, block: &quorum_types::Block, statedb: &Rc<StateDb>, private_state_repo: &Repo, cfg: VmConfig) -> Result<ProcessResult, Error> {
        let bc: Arc<BlockChain> = self.bc.upgrade().expect("blockchain dropped while its processor is in use");
        let bc_ctx: Arc<dyn ChainContext> = bc.clone();
        let mut receipts: Vec<Receipt> = Vec::new();
        let used_gas = Rc::new(Cell::new(0u64));
        let mut header = block.header();
        let mut all_logs: Vec<Log> = Vec::new();
        let mut gp = GasPool::default();
        gp.add_gas(block.gas_limit());

        let mut private_receipts: Vec<Receipt> = Vec::new();

        // Mutate the block and state according to any hard-fork specs
        if self.config.dao_fork_support && self.config.dao_fork_block.as_ref() == Some(&block.number()) {
            misc::apply_dao_hard_fork(statedb);
        }
        let block_context = new_evm_block_context(&header, Some(bc_ctx.clone()), None);
        // Iterate over and process the individual transactions
        for (i, tx) in block.transactions().iter().enumerate() {
            let mps_receipt = handle_mps(i, tx, &mut gp, &used_gas, &cfg, statedb, Some(private_state_repo), &self.config, Some(&bc_ctx), &header, false, false)?;

            // handling transaction in 2 scenarios:
            // 1. For MPS, the target private state being applied would be the EmptyPrivateState.
            //    This must be last to avoid contract address collisions.
            // 2. For orignal SPS design, the target private state is the single private state
            //
            // in both cases, privateStateRepo is responsible to return the appropriate private
            // state for execution and a bool flag to enable the privacy execution
            let private_state_db = private_state_repo.default_state().map_err(Error::Other)?;
            private_state_db.prepare(tx.hash(), block.hash(), i);
            statedb.prepare(tx.hash(), block.hash(), i);

            // Quorum - check for account permissions to execute the transaction
            if permission::is_v2_permission() {
                if let Err(e) = permission::check_account_permission(&tx.from(), tx.to().as_ref(), &tx.value(), tx.data(), tx.gas(), &tx.gas_price()) {
                    return Err(tx_err(i, tx, Error::Other(e)));
                }
            }

            if self.config.is_quorum && !self.config.is_gas_price_enabled(&header.number) && tx.gas_price() > U256::ZERO {
                return Err(tx_err(i, tx, Error::InvalidGasPrice));
            }

            let signer = make_signer(&self.config, &header.number);
            let msg = tx.as_message(&*signer).map_err(|e| tx_err(i, tx, Error::Other(e.to_string())))?;

            // Quorum: this tx needs to be applied as if we were not a party
            let msg = msg.with_empty_private_data(private_state_repo.is_mps() && tx.is_private());

            let tx_context = new_evm_tx_context(&msg);
            let public_handle: StateHandle = statedb.clone();
            let private_handle: StateHandle = private_state_db_for_txn(self.config.is_quorum, tx, statedb, &private_state_db);
            let mut vmenv = Evm::new(block_context.clone(), tx_context, public_handle, private_handle, self.config.clone(), cfg.clone());
            vmenv.set_current_tx(Some(tx.clone()));
            // the same transaction object is used for multiple executions (clear the privacy
            // metadata - it should be updated after privacyManager.receive)
            vmenv.set_tx_privacy_metadata(None);
            let (mut receipt, private_receipt) = apply_transaction_inner(
                &msg,
                &self.config,
                Some(&bc_ctx),
                None,
                &mut gp,
                statedb,
                &private_state_db,
                &header,
                tx,
                &used_gas,
                &mut vmenv,
                &cfg,
                private_state_repo.is_mps(),
                Some(private_state_repo),
            )
            .map_err(|e| tx_err(i, tx, e))?;

            all_logs.extend(receipt.logs.iter().cloned());

            // if the private receipt is nil this means the tx was public and we do not need to
            // apply the additional logic.
            if let Some(private_receipt) = private_receipt {
                let (new_private_receipt, private_logs) = handle_private_receipt(&mut receipt, private_receipt, mps_receipt.as_ref(), tx, &private_state_db, Some(private_state_repo), Some(&bc_ctx));
                private_receipts.push(new_private_receipt);
                all_logs.extend(private_logs);
            }
            receipts.push(receipt);
        }
        // Finalize the block, applying any consensus engine specific extras (e.g. block rewards)
        self.engine.finalize(&*bc, &mut header, statedb, block.transactions(), block.uncles());

        Ok((receipts, private_receipts, all_logs, used_gas.get()))
    }
}

/// Quorum
pub fn handle_private_receipt(
    receipt: &mut Receipt,
    private_receipt: Receipt,
    mps_receipt: Option<&Receipt>,
    tx: &Transaction,
    private_state_db: &Rc<StateDb>,
    private_state_repo: Option<&Repo>,
    bc: Option<&Arc<dyn ChainContext>>,
) -> (Receipt, Vec<Log>) {
    let mut private_logs: Vec<Log> = Vec::new();
    let mut private_receipt = private_receipt;

    if tx.is_privacy_marker() {
        // This was a public privacy marker transaction, so we need to handle two scenarios:
        //	1) MPS: privateReceipt is an auxiliary MPS receipt which contains actual private receipts in PSReceipts[]
        //	2) non-MPS: privateReceipt is the actual receipt for the inner private transaction
        // In both cases we return a receipt for the public PMT, which holds the private
        // receipt(s) in PSReceipts[], and we then discard the privateReceipt.
        match private_state_repo {
            Some(repo) if repo.is_mps() => {
                receipt.ps_receipts = private_receipt.ps_receipts.clone();
                private_logs.extend(private_receipt.logs.iter().cloned());
            }
            _ => {
                let repo = private_state_repo.expect("private state repository");
                let mut m: BTreeMap<PrivateStateIdentifier, Receipt> = BTreeMap::new();
                m.insert(repo.default_state_metadata().id.clone(), private_receipt.clone());
                receipt.ps_receipts = Some(m);
                private_logs.extend(private_receipt.logs.iter().cloned());
                if let Some(bc) = bc {
                    bc.check_and_set_private_state(&private_receipt.logs, private_state_db, &repo.default_state_metadata().id);
                }
            }
        }

        // There should be no auxiliary receipt from MPS execution, just logging in case this ever occurs
        if mps_receipt.is_some() {
            log::error!("Unexpected MPS auxiliary receipt, when processing a privacy marker transaction");
        }
        (private_receipt, private_logs)
    } else {
        // This was a regular private transaction.
        private_logs.extend(private_receipt.logs.iter().cloned());
        let repo = private_state_repo.expect("private state repository");
        if let Some(bc) = bc {
            bc.check_and_set_private_state(&private_receipt.logs, private_state_db, &repo.default_state_metadata().id);
        }

        // handling the auxiliary receipt from MPS execution
        if let Some(mps) = mps_receipt {
            private_receipt.ps_receipts = mps.ps_receipts.clone();
            private_logs.extend(mps.logs.iter().cloned());
        }
        (private_receipt, private_logs)
    }
}

/// Quorum
/// returns the privateStateDB to be used for a transaction
pub fn private_state_db_for_txn(is_quorum: bool, tx: &Transaction, state_db: &Rc<StateDb>, private_state_db: &Rc<StateDb>) -> StateHandle {
    if is_quorum && (tx.is_private() || tx.is_privacy_marker()) {
        return private_state_db.clone();
    }
    state_db.clone()
}

/// Quorum
/// handling MPS scenario for a private transaction
///
/// handleMPS returns the auxiliary receipt and not the standard receipt
#[allow(clippy::too_many_arguments)]
pub fn handle_mps(
    ti: usize,
    tx: &Arc<Transaction>,
    gp: &mut GasPool,
    used_gas: &Rc<Cell<u64>>,
    cfg: &VmConfig,
    statedb: &Rc<StateDb>,
    private_state_repo: Option<&Repo>,
    config: &Arc<ChainConfig>,
    bc: Option<&Arc<dyn ChainContext>>,
    header: &Header,
    apply_on_parties_only: bool,
    is_inner_private_txn: bool,
) -> Result<Option<Receipt>, Error> {
    if let Some(repo) = private_state_repo {
        if tx.is_private() && repo.is_mps() {
            let header_hash = header.hash();
            let public_state_db_factory = || {
                let db = Rc::new(statedb.copy());
                db.prepare(tx.hash(), header_hash, ti);
                db
            };
            let private_state_db_factory = |psi: &PrivateStateIdentifier| -> Result<Rc<StateDb>, Error> {
                let db = repo.state_psi(psi).map_err(Error::Other)?;
                db.prepare(tx.hash(), header_hash, ti);
                Ok(db)
            };
            return apply_transaction_on_mps(
                config,
                bc,
                None,
                gp,
                &public_state_db_factory,
                &private_state_db_factory,
                header,
                tx,
                used_gas,
                cfg,
                repo,
                apply_on_parties_only,
                is_inner_private_txn,
            )
            .map(Some);
        }
    }
    Ok(None)
}

/// Quorum
/// ApplyTransactionOnMPS runs the transaction on multiple private states which the transaction
/// is designated to.
///
/// For each designated private state, the transaction is ran only ONCE.
///
/// ApplyTransactionOnMPS returns the auxiliary receipt which is mainly used to capture multiple
/// private receipts and logs array. Logs are decorated with types.PrivateStateIdentifier
///
/// The originalGP gas pool will not be modified
#[allow(clippy::too_many_arguments)]
pub fn apply_transaction_on_mps(
    config: &Arc<ChainConfig>,
    bc: Option<&Arc<dyn ChainContext>>,
    author: Option<&Address>,
    original_gp: &GasPool,
    public_state_db_factory: &dyn Fn() -> Rc<StateDb>,
    private_state_db_factory: &dyn Fn(&PrivateStateIdentifier) -> Result<Rc<StateDb>, Error>,
    header: &Header,
    tx: &Arc<Transaction>,
    used_gas: &Rc<Cell<u64>>,
    cfg: &VmConfig,
    private_state_repo: &Repo,
    apply_on_parties_only: bool,
    is_inner_private_txn: bool,
) -> Result<Receipt, Error> {
    let mut mps_receipt = Receipt { ps_receipts: Some(BTreeMap::new()), logs: Vec::new(), ..Default::default() };
    let received = private::receive(&EncryptedPayloadHash::from_bytes(tx.data())).map_err(Error::Other)?;
    let bc = bc.expect("chain context is required to apply a transaction on multiple private states");
    let psm = bc.private_state_manager();
    let mut target_psi: std::collections::HashSet<PrivateStateIdentifier> = std::collections::HashSet::new();
    for managed_party in &received.managed_parties {
        let ps_metadata = psm.resolve_for_managed_party(managed_party).map_err(Error::Other)?;
        target_psi.insert(ps_metadata.id.clone());
    }
    // execute in all the managed private states
    // TODO this could be enhanced to run in parallel
    for psi in psm.psis() {
        if let Some(o) = &cfg.apply_on_party_override {
            if *o != psi.to_string() {
                continue;
            }
        }
        let apply_as_party = target_psi.contains(&psi);
        if !apply_as_party && apply_on_parties_only {
            continue;
        }
        let private_state_db = private_state_db_factory(&psi)?;
        let public_state_db = public_state_db_factory();

        // use a clone of the gas pool (as we don't want to consume gas multiple times for each
        // MPS execution, which might blow the block gasLimit on MPS node)
        let mut gp = GasPool::default();
        gp.add_gas(original_gp.gas());

        let (_, private_receipt) = apply_transaction(
            config,
            Some(bc),
            author,
            &mut gp,
            &public_state_db,
            &private_state_db,
            header,
            tx,
            used_gas,
            cfg,
            !apply_as_party,
            Some(private_state_repo),
            is_inner_private_txn,
        )?;
        let mut private_receipt = private_receipt.ok_or_else(|| Error::Other("missing private receipt".into()))?;

        // set the PSI for each log (so that the filter system knows for what private state they
        // are) we don't care about the empty privateReceipt (as we'll execute the transaction on
        // the empty state anyway)
        if apply_as_party {
            for l in private_receipt.logs.iter_mut() {
                l.psi = psi.clone();
            }
            mps_receipt.logs.extend(private_receipt.logs.iter().cloned());
            mps_receipt.ps_receipts.as_mut().unwrap().insert(psi.clone(), private_receipt.clone());

            bc.check_and_set_private_state(&private_receipt.logs, &private_state_db, &psi);
        }
    }

    Ok(mps_receipt)
}

#[allow(clippy::too_many_arguments)]
fn apply_transaction_inner(
    msg: &quorum_types::Message,
    config: &Arc<ChainConfig>,
    bc: Option<&Arc<dyn ChainContext>>,
    author: Option<&Address>,
    gp: &mut GasPool,
    statedb: &Rc<StateDb>,
    private_state_db: &Rc<StateDb>,
    header: &Header,
    tx: &Arc<Transaction>,
    used_gas: &Rc<Cell<u64>>,
    evm: &mut Evm,
    cfg: &VmConfig,
    force_non_party: bool,
    private_state_repo: Option<&Repo>,
) -> Result<(Receipt, Option<Receipt>), Error> {
    // Create a new context to be used in the EVM environment.

    // Quorum
    let tx_index = statedb.tx_index();
    {
        let (bc, author, statedb, private_state_db, header, tx, used_gas, cfg, repo) =
            (bc.cloned(), author.copied(), statedb.clone(), private_state_db.clone(), header.clone(), tx.clone(), used_gas.clone(), cfg.clone(), private_state_repo.cloned());
        let inner_apply: InnerApplyFunc = Rc::new(move |evm: &mut Evm, inner_tx: &Transaction| {
            apply_inner_transaction(bc.as_ref(), author.as_ref(), &statedb, &private_state_db, &header, &tx, &used_gas, &cfg, force_non_party, repo.as_ref(), evm, inner_tx, tx_index).map_err(|e| e.to_string())
        });
        evm.inner_apply = Some(inner_apply);
    }
    // End Quorum

    // Apply the transaction to the current state (included in the env)
    let result = apply_message(evm, msg, gp)?;

    // Update the state with pending changes.
    let mut root: Vec<u8> = Vec::new();
    if config.is_byzantium(&header.number) {
        statedb.finalise(true);
    } else {
        root = statedb.intermediate_root(config.is_eip158(&header.number)).0.to_vec();
    }
    used_gas.set(used_gas.get().wrapping_add(result.used_gas));

    // Create a new receipt for the transaction, storing the intermediate root and gas used by the tx.
    let mut receipt = Receipt { tx_type: tx.tx_type(), post_state: root, cumulative_gas_used: used_gas.get(), ..Default::default() };

    // If this is a private transaction, the public receipt should always indicate success.
    if !(config.is_quorum && tx.is_private()) && result.failed() {
        receipt.status = RECEIPT_STATUS_FAILED;
    } else {
        receipt.status = RECEIPT_STATUS_SUCCESSFUL;
    }
    receipt.tx_hash = tx.hash();
    receipt.gas_used = result.used_gas;

    // If the transaction created a contract, store the creation address in the receipt.
    if msg.to().is_none() {
        receipt.contract_address = create_address(evm.tx_context.origin, tx.nonce());
    }

    // Set the receipt logs and create the bloom filter.
    receipt.logs = statedb.get_logs(&tx.hash());
    receipt.bloom = create_bloom(std::slice::from_ref(&receipt));
    receipt.block_hash = statedb.block_hash();
    receipt.block_number = Some(header.number);
    receipt.transaction_index = statedb.tx_index() as u64;
    // Quorum
    let mut private_receipt: Option<Receipt> = None;
    if config.is_quorum {
        if tx.is_private() {
            let mut private_root: Vec<u8> = Vec::new();
            if config.is_byzantium(&header.number) {
                private_state_db.finalise(true);
            } else {
                private_root = private_state_db.intermediate_root(config.is_eip158(&header.number)).0.to_vec();
            }
            let mut pr = Receipt::new(&private_root, result.failed(), used_gas.get());
            pr.tx_hash = tx.hash();
            pr.gas_used = result.used_gas;
            if msg.to().is_none() {
                pr.contract_address = create_address(evm.tx_context.origin, tx.nonce());
            }

            pr.logs = private_state_db.get_logs(&tx.hash());
            pr.bloom = create_bloom(std::slice::from_ref(&pr));
            private_receipt = Some(pr);
        } else if let Some(r) = evm.inner_private_receipt.take() {
            // This may have been a privacy marker transaction, in which case need to retrieve
            // the receipt for the inner private transaction (note that this can be an
            // mpsReceipt, containing private receipts in PSReceipts).
            private_receipt = Some(r);
        }
    }

    // Save revert reason if feature enabled
    if let Some(bc) = bc {
        if bc.quorum_config().revert_reason_enabled() {
            if let Some(revert_reason) = result.revert() {
                if config.is_quorum && tx.is_private() {
                    private_receipt.as_mut().expect("private receipt").revert_reason = Some(revert_reason);
                } else {
                    receipt.revert_reason = Some(revert_reason);
                }
            }
        }
    }
    // End Quorum

    Ok((receipt, private_receipt))
}

/// ApplyTransaction attempts to apply a transaction to the given state database and uses the
/// input parameters for its environment. It returns the receipt for the transaction, gas used
/// and an error if the transaction failed, indicating the block was invalid.
#[allow(clippy::too_many_arguments)]
pub fn apply_transaction(
    config: &Arc<ChainConfig>,
    bc: Option<&Arc<dyn ChainContext>>,
    author: Option<&Address>,
    gp: &mut GasPool,
    statedb: &Rc<StateDb>,
    private_state_db: &Rc<StateDb>,
    header: &Header,
    tx: &Arc<Transaction>,
    used_gas: &Rc<Cell<u64>>,
    cfg: &VmConfig,
    force_non_party: bool,
    private_state_repo: Option<&Repo>,
    is_inner_private_txn: bool,
) -> Result<(Receipt, Option<Receipt>), Error> {
    // Quorum - decide the privateStateDB to use
    let private_state_db_to_use = private_state_db_for_txn(config.is_quorum, tx, statedb, private_state_db);
    // End Quorum

    // Quorum - check for account permissions to execute the transaction
    if permission::is_v2_permission() {
        permission::check_account_permission(&tx.from(), tx.to().as_ref(), &tx.value(), tx.data(), tx.gas(), &tx.gas_price()).map_err(Error::Other)?;
    }

    if config.is_quorum && !config.is_gas_price_enabled(&header.number) && tx.gas_price() > U256::ZERO {
        return Err(Error::InvalidGasPrice);
    }

    let signer = make_signer(config, &header.number);
    let msg = tx.as_message(&*signer).map_err(|e| Error::Other(e.to_string()))?;
    // Quorum: this tx needs to be applied as if we were not a party
    let msg = msg.with_empty_private_data(force_non_party && tx.is_private());
    // Quorum: if this is the inner private txn of a PMT then need to indicate this
    let msg = msg.with_inner_private_flag(is_inner_private_txn);

    // Create a new context to be used in the EVM environment
    let block_context = new_evm_block_context(header, bc.cloned(), author);
    let tx_context = new_evm_tx_context(&msg);
    let public_handle: StateHandle = statedb.clone();
    let mut vmenv = Evm::new(block_context, tx_context, public_handle, private_state_db_to_use, config.clone(), cfg.clone());

    // the same transaction object is used for multiple executions (clear the privacy metadata -
    // it should be updated after privacyManager.receive)
    vmenv.set_current_tx(Some(tx.clone()));
    vmenv.set_tx_privacy_metadata(None);

    apply_transaction_inner(&msg, config, bc, author, gp, statedb, private_state_db, header, tx, used_gas, &mut vmenv, cfg, force_non_party, private_state_repo)
}

/// Quorum

/// ApplyInnerTransaction is called from within the Quorum precompile for privacy marker
/// transactions. It's a call back which essentially duplicates the logic in Process(), in this
/// case to process the actual private transaction.
#[allow(clippy::too_many_arguments)]
pub fn apply_inner_transaction(
    bc: Option<&Arc<dyn ChainContext>>,
    author: Option<&Address>,
    state_db: &Rc<StateDb>,
    private_state_db: &Rc<StateDb>,
    header: &Header,
    outer_tx: &Arc<Transaction>,
    used_gas: &Rc<Cell<u64>>,
    evm_conf: &VmConfig,
    force_non_party: bool,
    private_state_repo: Option<&Repo>,
    vmenv: &mut Evm,
    inner_tx: &Transaction,
    tx_index: usize,
) -> Result<(), Error> {
    // this should never happen, but added as sanity check
    if !inner_tx.is_private() {
        return Err(Error::Other("attempt to process non-private transaction from within ApplyInnerTransaction()".into()));
    }
    let inner_tx = Arc::new(inner_tx.clone());
    let bc_ctx = bc.expect("chain context");

    // create a single use gas pool (as we don't want the gas consumed by the inner tx to blow the
    // block gasLimit on a participant node)
    let mut single_use_gas_pool = GasPool::default();
    single_use_gas_pool.add_gas(inner_tx.gas());

    if let Some(repo) = private_state_repo {
        if repo.is_mps() {
            let mps_receipt = handle_mps(tx_index, &inner_tx, &mut single_use_gas_pool, used_gas, evm_conf, state_db, Some(repo), &bc_ctx.config(), Some(bc_ctx), header, true, true)?;

            // Store the auxiliary MPS receipt for the inner private transaction (this contains
            // private receipts in PSReceipts).
            vmenv.inner_private_receipt = mps_receipt;
            return Ok(());
        }
    }

    // defer prepareStates(outerTx, ...)
    prepare_states(&inner_tx, state_db, private_state_db, tx_index);
    let used = Rc::new(Cell::new(0u64));
    let r = apply_transaction(&bc_ctx.config(), Some(bc_ctx), author, &mut single_use_gas_pool, state_db, private_state_db, header, &inner_tx, &used, evm_conf, force_non_party, private_state_repo, true);
    prepare_states(outer_tx, state_db, private_state_db, tx_index);
    let (_, inner_private_receipt) = r?;

    if let Some(mut r) = inner_private_receipt {
        // (Go: `if innerPrivateReceipt.Logs == nil { ... = make([]*types.Log, 0) }`: an empty Vec)
        // Store the receipt for the inner private transaction.
        r.tx_hash = inner_tx.hash();
        vmenv.inner_private_receipt = Some(r);
    }

    Ok(())
}

/// Quorum
fn prepare_states(tx: &Transaction, state_db: &Rc<StateDb>, private_state_db: &Rc<StateDb>, tx_index: usize) {
    state_db.prepare(tx.hash(), state_db.block_hash(), tx_index);
    private_state_db.prepare(tx.hash(), private_state_db.block_hash(), tx_index);
}
