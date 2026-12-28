//! Port of `consensus/istanbul/backend/{backend,engine,handler}.go`: the Istanbul backend that
//! glues the IBFT/QBFT cores, the engines (header rules) and the vote snapshots to the node.
//!
//! The backend parts that need the node (`core.BlockChain`, the eth handler) are reached
//! through traits: `ChainHeaderReader` for the chain, `Broadcaster`/`Peer` for the network,
//! and a [`CoreFactory`] for the consensus cores.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, sync_channel, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::Duration;

use quorum_common::{keccak256, Address, Hash, U256};
use quorum_consensus::{
    sentinel_error, Broadcaster, ChainHeaderReader, ChainReader, Engine, Error, Handler, HasBadBlockFn, Istanbul, Protocol, Signal,
};
use quorum_crypto::PrivateKey;
use quorum_ethdb::Database;
use quorum_p2p::message::Msg;
use quorum_params::{BLOCK_HEADER_MODE, CONTRACT_MODE};
use quorum_state::StateDb;
use quorum_types::{Block, Header, Receipt, Transaction, ISTANBUL_DIGEST};

use crate::backend::{Backend as BackendTrait, Core, IstanbulEngine, VerifyResult};
use crate::backend_snapshot::{Snapshot, Tally, Vote};
use crate::config::Config;
use crate::errors::*;
use crate::events::{EventMux, FinalCommittedEvent, MessageEvent, RequestEvent};
use crate::lru::Lru;
use crate::types::Proposal;
use crate::utils::{get_signature_address, rlp_hash};
use crate::validator::{new_set, SortBy, ValidatorSet};
use crate::{ibft_engine, qbft_engine};

/// Number of blocks after which to save the vote snapshot to the database
pub const CHECKPOINT_INTERVAL: u64 = 1024;
/// Number of recent vote snapshots to keep in memory
pub const INMEMORY_SNAPSHOTS: usize = 128;
pub const INMEMORY_PEERS: usize = 40;
pub const INMEMORY_MESSAGES: usize = 1024;
const FETCHER_ID: &str = "istanbul";
/// eth.NewBlockMsg
pub const NEW_BLOCK_MSG: u64 = 0x07;
/// Go `istanbulMsg`
pub const ISTANBUL_MSG: u64 = 0x11;

#[allow(non_snake_case)]
mod sentinels {
    use super::*;
    sentinel_error!(pub ERR_DECODE_FAILED, "fail to decode istanbul message");
    sentinel_error!(pub ERR_PAYLOAD_READ_FAILED, "unable to read payload from message");
}
pub use sentinels::*;

/// Builds a consensus core (`ibftcore.New` / `qbftcore.New`) for the given backend.
pub type CoreFactory = Arc<dyn Fn(Arc<dyn BackendTrait>, Arc<Config>) -> Arc<dyn Core> + Send + Sync>;

type CurrentBlockFn = Arc<dyn Fn() -> Arc<Block> + Send + Sync>;
type HasBadBlockArc = Arc<dyn Fn(&dyn quorum_ethdb::Reader, &Hash) -> bool + Send + Sync>;

/// A Go `chan *types.Block` with capacity 1 (the commit channel).
pub(crate) struct CommitChan {
    pub(crate) tx: SyncSender<Arc<Block>>,
    pub(crate) rx: Mutex<Receiver<Arc<Block>>>,
}

impl CommitChan {
    fn new() -> Arc<CommitChan> {
        let (tx, rx) = sync_channel(1);
        Arc::new(CommitChan { tx, rx: Mutex::new(rx) })
    }
}

/// Go `backend.Backend`.
pub struct IstanbulBackend {
    me: Weak<IstanbulBackend>,
    config: Arc<Config>,
    private_key: Arc<PrivateKey>,
    #[allow(dead_code)]
    address: Address,
    core: Mutex<Option<Arc<dyn Core>>>,
    ibft_engine: ibft_engine::Engine,
    qbft_engine: qbft_engine::Engine,
    ibft_core_factory: RwLock<Option<CoreFactory>>,
    qbft_core_factory: RwLock<Option<CoreFactory>>,

    istanbul_event_mux: Arc<EventMux>,
    db: Arc<dyn Database>,
    chain: RwLock<Option<Arc<dyn ChainHeaderReader>>>,
    current_block: RwLock<Option<CurrentBlockFn>>,
    has_bad_block: RwLock<Option<HasBadBlockArc>>,

    /// the channel for istanbul engine notifications
    pub(crate) commit_ch: RwLock<Arc<CommitChan>>,
    pub(crate) proposed_block_hash: Mutex<Hash>,
    seal_mu: Arc<Mutex<()>>,
    /// guards `core_started` (Go `coreMu` + `coreStarted`)
    core_started: RwLock<bool>,

    /// Current list of candidates we are pushing
    candidates: RwLock<HashMap<Address, bool>>,
    /// Snapshots for recent blocks to speed up reorgs
    recents: Mutex<Lru<Hash, Arc<Snapshot>>>,

    broadcaster: RwLock<Option<Arc<dyn Broadcaster>>>,
    /// the cache of peer's messages
    pub(crate) recent_messages: Mutex<Lru<Address, Arc<Mutex<Lru<Hash, bool>>>>>,
    /// the cache of self messages
    pub(crate) known_messages: Mutex<Lru<Hash, bool>>,

    /// qbft consensus
    qbft_consensus_enabled: AtomicBool,
}

impl IstanbulBackend {
    /// Go `New`: creates a new Istanbul consensus backend.
    pub fn new(config: Arc<Config>, private_key: PrivateKey, db: Arc<dyn Database>) -> Arc<IstanbulBackend> {
        let address = quorum_crypto::pubkey_to_address(&private_key.public_key());
        let key = Arc::new(private_key);
        let sign_key = key.clone();
        let sign: ibft_engine::SignerFn = Arc::new(move |data: &[u8]| sign_data(&sign_key, address, data));
        Arc::new_cyclic(|me| IstanbulBackend {
            me: me.clone(),
            ibft_engine: ibft_engine::Engine::new(config.clone(), address, sign.clone()),
            qbft_engine: qbft_engine::Engine::new(config.clone(), address, sign),
            config,
            private_key: key,
            address,
            core: Mutex::new(None),
            // Go links the cores statically (`ibftcore.New` / `qbftcore.New`)
            ibft_core_factory: RwLock::new(Some(Arc::new(|b, c| crate::ibft_core::new(b, c) as Arc<dyn Core>))),
            qbft_core_factory: RwLock::new(Some(Arc::new(|b, c| crate::qbft_core::new(b, c) as Arc<dyn Core>))),
            istanbul_event_mux: EventMux::new(),
            db,
            chain: RwLock::new(None),
            current_block: RwLock::new(None),
            has_bad_block: RwLock::new(None),
            commit_ch: RwLock::new(CommitChan::new()),
            proposed_block_hash: Mutex::new(Hash::default()),
            seal_mu: Arc::new(Mutex::new(())),
            core_started: RwLock::new(false),
            candidates: RwLock::new(HashMap::new()),
            recents: Mutex::new(Lru::new(INMEMORY_SNAPSHOTS)),
            broadcaster: RwLock::new(None),
            recent_messages: Mutex::new(Lru::new(INMEMORY_PEERS)),
            known_messages: Mutex::new(Lru::new(INMEMORY_MESSAGES)),
            qbft_consensus_enabled: AtomicBool::new(false),
        })
    }

    /// Hands the chain to the backend without starting a consensus core. This is the part of
    /// `Start` that header verification, snapshots and the RPC API depend on; tools that only
    /// verify chains use it, the node calls `Istanbul::start`.
    pub fn attach_chain(
        &self,
        chain: Arc<dyn ChainHeaderReader>,
        current_block: Box<dyn Fn() -> Arc<Block> + Send + Sync>,
        has_bad_block: HasBadBlockFn,
    ) {
        *self.chain.write().unwrap() = Some(chain);
        *self.current_block.write().unwrap() = Some(Arc::from(current_block));
        let hb: HasBadBlockArc = Arc::new(move |db, h| has_bad_block(db, h));
        *self.has_bad_block.write().unwrap() = Some(hb);
    }

    /// Replaces the constructors of the IBFT and QBFT cores (tests; the defaults are the real cores).
    pub fn set_core_factories(&self, ibft: CoreFactory, qbft: CoreFactory) {
        *self.ibft_core_factory.write().unwrap() = Some(ibft);
        *self.qbft_core_factory.write().unwrap() = Some(qbft);
    }

    fn me(&self) -> Arc<IstanbulBackend> {
        self.me.upgrade().expect("backend alive")
    }

    pub fn config(&self) -> &Arc<Config> {
        &self.config
    }

    pub fn db(&self) -> &Arc<dyn Database> {
        &self.db
    }

    fn chain(&self) -> Option<Arc<dyn ChainHeaderReader>> {
        self.chain.read().unwrap().clone()
    }

    // ---------------------------------------------------------------- backend.go

    /// Go `Engine`.
    pub fn engine(&self) -> &dyn IstanbulEngine {
        self.engine_for_block_number(None)
    }

    /// Go `EngineForBlockNumber`.
    pub fn engine_for_block_number(&self, block_number: Option<&U256>) -> &dyn IstanbulEngine {
        match block_number {
            Some(n) if self.is_qbft_consensus_at(n) => &self.qbft_engine,
            None if self.is_qbft_consensus() => &self.qbft_engine,
            _ => &self.ibft_engine,
        }
    }

    /// Go `IsQBFTConsensus`.
    pub fn is_qbft_consensus(&self) -> bool {
        if self.qbft_consensus_enabled.load(Ordering::SeqCst) {
            return true;
        }
        if let Some(chain) = self.chain() {
            let qbft_enabled = self.is_qbft_consensus_at(&chain.current_header().number);
            self.qbft_consensus_enabled.store(qbft_enabled, Ordering::SeqCst);
            return qbft_enabled;
        }
        false
    }

    /// Go `IsQBFTConsensusAt`.
    pub fn is_qbft_consensus_at(&self, block_number: &U256) -> bool {
        self.config.is_qbft_consensus_at(Some(block_number))
    }

    /// Go `Address`.
    pub fn address(&self) -> Address {
        self.engine().address()
    }

    /// Go `Sign`.
    pub fn sign(&self, data: &[u8]) -> Result<Vec<u8>, Error> {
        sign_data(&self.private_key, self.address, data)
    }

    fn get_validators(&self, number: u64, hash: &Hash) -> ValidatorSet {
        let chain = match self.chain() {
            Some(c) => c,
            None => return new_set(&[], &self.config.proposer_policy),
        };
        match self.snapshot(&*chain, number, *hash, &[]) {
            Ok(snap) => snap.val_set.clone(),
            Err(_) => new_set(&[], &self.config.proposer_policy),
        }
    }

    fn start_ibft(&self) -> Result<(), Error> {
        log::info!("BFT: activate IBFT");
        self.config.proposer_policy.use_sort(SortBy::String);
        self.qbft_consensus_enabled.store(false, Ordering::SeqCst);
        let factory = self.ibft_core_factory.read().unwrap().clone().ok_or_else(|| Error::msg("IBFT core is not wired"))?;
        let core = factory(self.me(), self.config.clone());
        *self.core.lock().unwrap() = Some(core.clone());
        if let Err(e) = core.start() {
            log::error!("BFT: failed to activate IBFT err={e}");
            return Err(e);
        }
        Ok(())
    }

    fn start_qbft(&self) -> Result<(), Error> {
        log::info!("BFT: activate QBFT");
        self.config.proposer_policy.use_sort(SortBy::Byte);
        self.qbft_consensus_enabled.store(true, Ordering::SeqCst);
        let factory = self.qbft_core_factory.read().unwrap().clone().ok_or_else(|| Error::msg("QBFT core is not wired"))?;
        let core = factory(self.me(), self.config.clone());
        *self.core.lock().unwrap() = Some(core.clone());
        if let Err(e) = core.start() {
            log::error!("BFT: failed to activate QBFT err={e}");
            return Err(e);
        }
        Ok(())
    }

    fn stop_core(&self) -> Result<(), Error> {
        let core = self.core.lock().unwrap().take();
        if let Some(core) = core {
            log::info!("BFT: deactivate");
            if let Err(e) = core.stop() {
                log::error!("BFT: failed to deactivate err={e}");
                return Err(e);
            }
        }
        self.qbft_consensus_enabled.store(false, Ordering::SeqCst);
        Ok(())
    }

    /// Go `HasBadProposal`.
    fn has_bad_proposal_impl(&self, hash: &Hash) -> bool {
        match self.has_bad_block.read().unwrap().as_ref() {
            None => false,
            Some(f) => f(&*self.db as &dyn quorum_ethdb::Reader, hash),
        }
    }

    // ---------------------------------------------------------------- engine.go

    /// Go `verifyHeader`.
    fn verify_header_with_parents(&self, chain: &dyn ChainHeaderReader, header: &Header, parents: &[Arc<Header>]) -> Result<(), Error> {
        let snap = self.snapshot(chain, header.number.as_limbs()[0].wrapping_sub(1), header.parent_hash, parents)?;
        self.engine_for_block_number(Some(&header.number)).verify_header(chain, header, parents, &snap.val_set)
    }

    /// Go `snapshot`: retrieves the authorization snapshot at a given point in time.
    pub fn snapshot(&self, chain: &dyn ChainHeaderReader, mut number: u64, mut hash: Hash, parents: &[Arc<Header>]) -> Result<Arc<Snapshot>, Error> {
        // Search for a snapshot in memory or on disk for checkpoints
        let mut headers: Vec<Arc<Header>> = Vec::new();
        let mut parents = parents;
        let mut snap: Option<Arc<Snapshot>> = None;
        while snap.is_none() {
            // If an in-memory snapshot was found, use that
            if let Some(s) = self.recents.lock().unwrap().get(&hash).cloned() {
                snap = Some(s);
                break;
            }
            // If an on-disk checkpoint snapshot can be found, use that
            if number % CHECKPOINT_INTERVAL == 0 {
                if let Ok(s) = Snapshot::load(self.config.get_config(&U256::from(number)).epoch, &*self.db, &hash) {
                    snap = Some(Arc::new(s));
                    break;
                }
            }
            // If we're at block zero, make a snapshot
            if number == 0 {
                let genesis = chain.get_header_by_number(0).ok_or(quorum_consensus::ERR_UNKNOWN_ANCESTOR)?;
                let empty = new_set(&[], &self.config.proposer_policy);
                if let Err(e) = self.engine_for_block_number(Some(&U256::ZERO)).verify_header(chain, &genesis, &[], &empty) {
                    log::error!("BFT: invalid genesis block err={e}");
                    return Err(e);
                }
                let validators: Vec<Address>;
                // Get the validators from the contract if configured
                let validator_contract = self.config.get_validator_contract_address(&U256::ZERO);
                if validator_contract != Address::default() && self.config.get_validator_selection_mode(&U256::ZERO) == CONTRACT_MODE {
                    validators = crate::contract::get_validators(self.config.client.as_deref(), &validator_contract, Some(U256::ZERO))
                        .map_err(|e| {
                            log::error!("BFT: invalid smart contract in genesis alloc err={e}");
                            e
                        })?;
                } else {
                    let validators_from_config = self.config.get_validators_at(&U256::ZERO);
                    if !validators_from_config.is_empty() {
                        validators = validators_from_config;
                        log::info!("BFT: Initialising snap with config validators");
                    } else {
                        validators = self.engine_for_block_number(Some(&U256::ZERO)).extract_genesis_validators(&genesis).map_err(|e| {
                            log::error!("BFT: invalid genesis block err={e}");
                            e
                        })?;
                    }
                }
                let s = Snapshot::new(
                    self.config.get_config(&U256::from(number)).epoch,
                    0,
                    genesis.hash(),
                    new_set(&validators, &self.config.proposer_policy),
                );
                self.store_snap(&s)?;
                snap = Some(Arc::new(s));
                break;
            }
            // No snapshot for this header, gather the header and move backward
            let header: Arc<Header> = if let Some(last) = parents.last() {
                // If we have explicit parents, pick from there (enforced)
                if last.hash() != hash || last.number.as_limbs()[0] != number {
                    return Err(quorum_consensus::ERR_UNKNOWN_ANCESTOR);
                }
                let h = last.clone();
                parents = &parents[..parents.len() - 1];
                h
            } else {
                // No explicit parents (or no more left), reach out to the database
                chain.get_header(&hash, number).ok_or(quorum_consensus::ERR_UNKNOWN_ANCESTOR)?
            };
            number = number.wrapping_sub(1);
            hash = header.parent_hash;
            headers.push(header);
        }
        let base = snap.unwrap();
        // Previous snapshot found, apply any pending headers on top of it
        headers.reverse();
        let mut result: Arc<Snapshot> = if headers.is_empty() { base } else { Arc::new(self.snap_apply(&base, &headers)?) };
        self.recents.lock().unwrap().add(result.hash, result.clone());

        // (Go reuses the loop variable `number` here: it holds the number of the block the walk
        // back stopped at, which is where the transition / contract lookups are made.)
        let target_block_height = U256::from(number);
        let validator_contract = self.config.get_validator_contract_address(&target_block_height);
        let mut new_val_set: Option<ValidatorSet> = None;
        if headers.is_empty() && validator_contract != Address::default() && self.config.get_validator_selection_mode(&target_block_height) == CONTRACT_MODE {
            // Get the validators from the contract
            log::trace!("Applying snap with smart contract validators address={validator_contract:?}");
            let validators = crate::contract::get_validators(self.config.client.as_deref(), &validator_contract, Some(target_block_height))
                .map_err(|e| {
                    log::error!("BFT: invalid validator smart contract err={e}");
                    e
                })?;
            new_val_set = Some(new_set(&validators, &self.config.proposer_policy));
        } else {
            let validators_from_transitions = self.config.get_validators_at(&target_block_height);
            if !validators_from_transitions.is_empty() && self.config.get_validator_selection_mode(&target_block_height) == BLOCK_HEADER_MODE {
                new_val_set = Some(new_set(&validators_from_transitions, &self.config.proposer_policy));
            }
        }
        if let Some(vs) = new_val_set {
            let mut s = clone_snapshot(&result);
            s.val_set = vs;
            result = Arc::new(s);
            self.recents.lock().unwrap().add(result.hash, result.clone());
        }
        // If we've generated a new checkpoint snapshot, save to disk
        if result.number % CHECKPOINT_INTERVAL == 0 && !headers.is_empty() {
            self.store_snap(&result)?;
        }
        Ok(result)
    }

    fn store_snap(&self, snap: &Snapshot) -> Result<(), Error> {
        log::debug!("BFT: store snapshot to database number={}", snap.number);
        snap.store(&*self.db).map_err(|e| {
            log::error!("BFT: failed to store snapshot to database err={e}");
            e
        })
    }

    /// Go `snapApply`: creates a new snapshot by applying the given headers to the original
    /// one.
    fn snap_apply(&self, snap: &Arc<Snapshot>, headers: &[Arc<Header>]) -> Result<Snapshot, Error> {
        // Sanity check that the headers can be applied
        for i in 0..headers.len().saturating_sub(1) {
            if headers[i + 1].number.as_limbs()[0] != headers[i].number.as_limbs()[0].wrapping_add(1) {
                return Err(ERR_INVALID_VOTING_CHAIN());
            }
        }
        if headers[0].number.as_limbs()[0] != snap.number.wrapping_add(1) {
            return Err(ERR_INVALID_VOTING_CHAIN());
        }
        // Iterate through the headers and create a new snapshot
        let mut snap_cpy = snap.copy();
        for header in headers {
            self.snap_apply_header(&mut snap_cpy, header)?;
        }
        snap_cpy.number += headers.len() as u64;
        snap_cpy.hash = headers[headers.len() - 1].hash();
        Ok(snap_cpy)
    }

    /// Go `snapApplyHeader`.
    fn snap_apply_header(&self, snap: &mut Snapshot, header: &Header) -> Result<(), Error> {
        log::trace!("BFT: apply header to voting snapshot number={}", header.number);
        // Remove any votes on checkpoint blocks
        let number = header.number.as_limbs()[0];
        if number % snap.epoch == 0 {
            snap.votes = None;
            snap.tally = BTreeMap::new();
        }
        // Resolve the authorization key and check against validators
        let engine = self.engine_for_block_number(Some(&header.number));
        let validator = engine.author(header).map_err(|e| {
            log::error!("BFT: invalid header author err={e}");
            e
        })?;
        if snap.val_set.get_by_address(&validator).1.is_none() {
            log::error!("BFT: header author is not a validator");
            return Err(ERR_UNAUTHORIZED());
        }
        // Read vote from header
        let (candidate, authorize) = engine.read_vote(header).map_err(|e| {
            log::error!("BFT: invalid header vote err={e}");
            e
        })?;
        // Header authorized, discard any previous votes from the validator
        let prev = snap.votes.as_ref().and_then(|vs| vs.iter().position(|v| v.validator == validator && v.address == candidate));
        if let Some(i) = prev {
            // Uncast the vote from the cached tally
            let (a, au) = {
                let v = &snap.votes.as_ref().unwrap()[i];
                (v.address, v.authorize)
            };
            snap.uncast(&a, au);
            // Uncast the vote from the chronological list
            snap.votes.as_mut().unwrap().remove(i);
            // only one vote allowed
        }
        // Tally up the new vote from the validator
        if snap.cast(&candidate, authorize) {
            snap.votes.get_or_insert_with(Vec::new).push(Vote { validator, block: number, address: candidate, authorize });
        }
        // If the vote passed, update the list of validators
        let tally = snap.tally.get(&candidate).copied().unwrap_or(Tally { authorize: false, votes: 0 });
        if tally.votes > (snap.val_set.size() / 2) as i64 {
            if tally.authorize {
                log::info!("BFT: reached majority to add validator");
                snap.val_set.add_validator(&candidate);
            } else {
                log::info!("BFT: reached majority to remove validator");
                snap.val_set.remove_validator(&candidate);
                // Discard any previous votes the deauthorized validator cast
                let mut i = 0;
                while snap.votes.as_ref().map_or(false, |vs| i < vs.len()) {
                    let (vv, va, vau) = {
                        let v = &snap.votes.as_ref().unwrap()[i];
                        (v.validator, v.address, v.authorize)
                    };
                    if vv == candidate {
                        // Uncast the vote from the cached tally
                        snap.uncast(&va, vau);
                        // Uncast the vote from the chronological list
                        snap.votes.as_mut().unwrap().remove(i);
                        continue;
                    }
                    i += 1;
                }
            }
            // Discard any previous votes around the just changed account
            if let Some(vs) = snap.votes.as_mut() {
                vs.retain(|v| v.address != candidate);
            }
            snap.tally.remove(&candidate);
        }
        Ok(())
    }
}



// ------------------------------------------------------------------------ istanbul.Backend

impl BackendTrait for IstanbulBackend {
    fn address(&self) -> Address {
        IstanbulBackend::address(self)
    }

    /// Go `Validators`: the validator set of the given proposal (the snapshot at its number
    /// and hash).
    fn validators(&self, proposal: &Proposal) -> ValidatorSet {
        self.get_validators(proposal.header_ref().number.as_limbs()[0], &proposal.hash())
    }

    fn event_mux(&self) -> Arc<EventMux> {
        self.istanbul_event_mux.clone()
    }

    /// Go `Broadcast`: implements istanbul.Backend.Broadcast.
    fn broadcast(&self, val_set: &ValidatorSet, code: u64, payload: &[u8]) -> Result<(), Error> {
        // send to others
        let _ = self.gossip(val_set, code, payload);
        // send to self
        let _ = self.istanbul_event_mux.post(MessageEvent { code, payload: payload.to_vec() });
        Ok(())
    }

    /// Go `Gossip`: implements istanbul.Backend.Gossip.
    fn gossip(&self, val_set: &ValidatorSet, code: u64, payload: &[u8]) -> Result<(), Error> {
        let hash = rlp_hash(&payload.to_vec());
        self.known_messages.lock().unwrap().add(hash, true);

        let mut targets: HashMap<Address, bool> = HashMap::new();
        for val in val_set.list() {
            if val.address() != IstanbulBackend::address(self) {
                targets.insert(val.address(), true);
            }
        }
        let broadcaster = self.broadcaster.read().unwrap().clone();
        if let Some(b) = broadcaster {
            if !targets.is_empty() {
                let ps = b.find_peers(&targets);
                for (addr, p) in ps {
                    let m: Arc<Mutex<Lru<Hash, bool>>> = {
                        let mut recent = self.recent_messages.lock().unwrap();
                        let existing = recent.get(&addr).cloned();
                        match existing {
                            Some(m) => {
                                if m.lock().unwrap().get(&hash).is_some() {
                                    continue;
                                }
                                m
                            }
                            None => Arc::new(Mutex::new(Lru::new(INMEMORY_MESSAGES))),
                        }
                    };
                    m.lock().unwrap().add(hash, true);
                    self.recent_messages.lock().unwrap().add(addr, m);

                    let payload = payload.to_vec();
                    if self.is_qbft_consensus() {
                        let mut outbound_code = ISTANBUL_MSG;
                        if crate::qbft_types::message_codes().contains(&code) {
                            outbound_code = code;
                        }
                        std::thread::spawn(move || {
                            let _ = p.send_qbft_consensus(outbound_code, &payload);
                        });
                    } else {
                        std::thread::spawn(move || {
                            let _ = p.send_consensus(ISTANBUL_MSG, &payload);
                        });
                    }
                }
            }
        }
        Ok(())
    }

    /// Go `Commit`: implements istanbul.Backend.Commit.
    fn commit(&self, proposal: &Proposal, seals: &[Vec<u8>], round: &U256) -> Result<(), Error> {
        // Check if the proposal is a valid block
        let mut h = proposal.header();
        self.engine_for_block_number(Some(&h.number)).commit_header(&mut h, seals, round)?;
        // The commit is successful: the registered validator sets are stale
        self.config.proposer_policy.clear_registry();
        let block = Arc::new(proposal.with_seal(&h));
        log::info!("BFT: block proposal committed hash={:?} number={}", proposal.hash(), proposal.header_ref().number);

        // - if the proposed and committed blocks are the same, send the proposed hash
        //   to commit channel, which is being watched inside the engine.Seal() function.
        // - otherwise, we try to insert the block.
        // -- if success, the ChainHeadEvent event will be broadcasted, try to build
        //    the next block and the previous Seal() will be stopped.
        // -- otherwise, a error will be returned and a round change event will be fired.
        if *self.proposed_block_hash.lock().unwrap() == block.hash() {
            // feed block hash to Seal() and wait the Seal() result
            let ch = self.commit_ch.read().unwrap().clone();
            let _ = ch.tx.send(block);
            return Ok(());
        }
        let broadcaster = self.broadcaster.read().unwrap().clone();
        if let Some(b) = broadcaster {
            b.enqueue(FETCHER_ID, block);
        }
        Ok(())
    }

    /// Go `Verify`: implements istanbul.Backend.Verify.
    fn verify(&self, proposal: &Proposal) -> VerifyResult {
        // Check if the proposal is a valid block
        let block = proposal;
        // check bad block
        if self.has_bad_proposal_impl(&block.hash()) {
            log::warn!("BFT: bad block proposal");
            return (Duration::ZERO, Err(ERR_BLACKLISTED_HASH()));
        }
        let header = block.header_ref();
        let chain = match self.chain() {
            Some(c) => c,
            None => return (Duration::ZERO, Err(Error::msg("engine not started"))),
        };
        let snap = match self.snapshot(&*chain, header.number.as_limbs()[0].wrapping_sub(1), header.parent_hash, &[]) {
            Ok(s) => s,
            Err(e) => return (Duration::ZERO, Err(e)),
        };
        self.engine_for_block_number(Some(&header.number)).verify_block_proposal(&*chain, block, &snap.val_set)
    }

    fn sign(&self, data: &[u8]) -> Result<Vec<u8>, Error> {
        IstanbulBackend::sign(self, data)
    }

    /// Go `SignWithoutHashing`.
    fn sign_without_hashing(&self, data: &[u8]) -> Result<Vec<u8>, Error> {
        quorum_crypto::sign(data, &self.private_key).map(|s| s.to_vec()).map_err(Error::other)
    }

    /// Go `CheckSignature`: implements istanbul.Backend.CheckSignature.
    fn check_signature(&self, data: &[u8], address: &Address, sig: &[u8]) -> Result<(), Error> {
        let signer = get_signature_address(data, sig)?;
        // Compare derived addresses
        if signer != *address {
            return Err(ERR_INVALID_SIGNATURE());
        }
        Ok(())
    }

    /// Go `LastProposal`: implements istanbul.Backend.LastProposal.
    fn last_proposal(&self) -> (Option<Proposal>, Address) {
        let f = match self.current_block.read().unwrap().clone() {
            Some(f) => f,
            None => return (None, Address::default()),
        };
        let block = f();
        let mut proposer = Address::default();
        // Return header only block here if it is genesis block
        if block.header_ref().number > U256::ZERO {
            match Engine::author(self, block.header_ref()) {
                Ok(a) => proposer = a,
                Err(e) => {
                    log::error!("BFT: last block proposal invalid err={e}");
                    return (None, Address::default());
                }
            }
        }
        (Some(block), proposer)
    }

    /// Go `HasPropsal`: implements istanbul.Backend.HasProposal.
    fn has_propsal(&self, hash: &Hash, number: &U256) -> bool {
        match self.chain() {
            Some(c) => c.get_header(hash, number.as_limbs()[0]).is_some(),
            None => false,
        }
    }

    /// Go `GetProposer`: implements istanbul.Backend.GetProposer.
    fn get_proposer(&self, number: u64) -> Address {
        if let Some(c) = self.chain() {
            if let Some(h) = c.get_header_by_number(number) {
                return Engine::author(self, &h).unwrap_or_default();
            }
        }
        Address::default()
    }

    /// Go `ParentValidators`: implements istanbul.Backend.ParentValidators.
    fn parent_validators(&self, proposal: &Proposal) -> ValidatorSet {
        self.get_validators(proposal.header_ref().number.as_limbs()[0].wrapping_sub(1), &proposal.header_ref().parent_hash)
    }

    fn has_bad_proposal(&self, hash: &Hash) -> bool {
        self.has_bad_proposal_impl(hash)
    }

    fn close(&self) -> Result<(), Error> {
        Ok(())
    }

    fn is_qbft_consensus_at(&self, block_number: &U256) -> bool {
        IstanbulBackend::is_qbft_consensus_at(self, block_number)
    }

    /// Go `StartQBFTConsensus`: switches from IBFT to QBFT.
    fn start_qbft_consensus(&self) -> Result<(), Error> {
        log::info!("BFT: switch from IBFT to QBFT");
        self.stop_core()?;
        self.start_qbft()
    }
}

// -------------------------------------------------------------------- consensus.Engine

impl Engine for IstanbulBackend {
    /// Go `Author`: implements consensus.Engine, returning the Ethereum address recovered
    /// from the signature in the header's extra-data section.
    fn author(&self, header: &Header) -> Result<Address, Error> {
        self.engine_for_block_number(Some(&header.number)).author(header)
    }

    /// Go `VerifyHeader`: checks whether a header conforms to the consensus rules of a given
    /// engine. Verifying the seal may be done optionally here, or explicitly via the VerifySeal
    /// method.
    fn verify_header(&self, chain: &dyn ChainHeaderReader, header: &Header, _seal: bool) -> Result<(), Error> {
        self.verify_header_with_parents(chain, header, &[])
    }

    /// Go `VerifyHeaders`: similar to VerifyHeader, but verifies a batch of headers. The method
    /// returns a quit channel to abort the operations and a results channel to retrieve the
    /// async verifications (the order is that of the input slice).
    fn verify_headers(
        &self,
        chain: Arc<dyn ChainHeaderReader>,
        headers: Vec<Arc<Header>>,
        _seals: Vec<bool>,
    ) -> (Signal, Receiver<Result<(), Error>>) {
        let abort = Signal::new();
        let (tx, rx) = channel();
        let (me, quit) = (self.me(), abort.clone());
        std::thread::spawn(move || {
            let mut errored = false;
            for (i, header) in headers.iter().enumerate() {
                let err = if errored {
                    Err(quorum_consensus::ERR_UNKNOWN_ANCESTOR)
                } else {
                    me.verify_header_with_parents(&*chain, header, &headers[..i])
                };
                if err.is_err() {
                    errored = true;
                }
                if quit.is_closed() {
                    return;
                }
                if tx.send(err).is_err() {
                    return;
                }
            }
        });
        (abort, rx)
    }

    /// Go `VerifyUncles`: verifies that the given block's uncles conform to the consensus
    /// rules of a given engine.
    fn verify_uncles(&self, chain: &dyn ChainReader, block: &Block) -> Result<(), Error> {
        self.engine_for_block_number(Some(&block.header_ref().number)).verify_uncles(chain, block)
    }

    /// Go `Prepare`: initializes the consensus fields of a block header according to the rules
    /// of a particular engine. The changes are executed inline.
    fn prepare(&self, chain: &dyn ChainHeaderReader, header: &mut Header) -> Result<(), Error> {
        // Retrieve the snapshot needed to verify this header and cache it
        let snap = self.snapshot(chain, header.number.as_limbs()[0].wrapping_sub(1), header.parent_hash, &[])?;
        let engine = self.engine_for_block_number(Some(&header.number));
        engine.prepare(chain, header, &snap.val_set)?;

        // get valid candidate list
        let (addresses, authorizes): (Vec<Address>, Vec<bool>) = {
            let candidates = self.candidates.read().unwrap();
            candidates.iter().filter(|(a, au)| snap.check_vote(a, **au)).map(|(a, au)| (*a, *au)).unzip()
        };
        if !addresses.is_empty() {
            // add validator voting in header
            let index = rand_below(addresses.len());
            if let Err(e) = engine.write_vote(header, &addresses[index], authorizes[index]) {
                log::error!("BFT: error writing validator vote err={e}");
                return Err(e);
            }
        }
        Ok(())
    }

    fn finalize(&self, chain: &dyn ChainHeaderReader, header: &mut Header, state: &StateDb, txs: &[Arc<Transaction>], uncles: &[Header]) {
        let n = header.number;
        self.engine_for_block_number(Some(&n)).finalize(chain, header, state, txs, uncles)
    }

    fn finalize_and_assemble(
        &self,
        chain: &dyn ChainHeaderReader,
        header: &mut Header,
        state: &StateDb,
        txs: &[Arc<Transaction>],
        uncles: &[Header],
        receipts: &[Receipt],
    ) -> Result<Block, Error> {
        let n = header.number;
        self.engine_for_block_number(Some(&n)).finalize_and_assemble(chain, header, state, txs, uncles, receipts)
    }

    /// Go `Seal`: generates a new block for the given input block with the local miner's seal
    /// place on top.
    fn seal(
        &self,
        chain: Arc<dyn ChainHeaderReader>,
        block: Arc<Block>,
        results: Sender<Arc<Block>>,
        stop: Signal,
    ) -> Result<(), Error> {
        // update the block header timestamp and signature and propose the block to core engine
        let header = block.header();
        let number = header.number.as_limbs()[0];

        // Bail out if we're unauthorized to sign a block
        let snap = self.snapshot(&*chain, number.wrapping_sub(1), header.parent_hash, &[])?;
        let block = Arc::new(self.engine_for_block_number(Some(&header.number)).seal(&*chain, &block, &snap.val_set)?);

        let delay = crate::engine_util::time_until_unix(block.header_ref().time);
        let me = self.me();
        std::thread::spawn(move || {
            // wait for the timestamp of header, use this to adjust the block period
            if stop.wait_timeout(delay) {
                return;
            }
            // get the proposed block hash and clear it if the seal() is completed.
            let _seal_guard = me.seal_mu.lock().unwrap();
            *me.proposed_block_hash.lock().unwrap() = block.hash();
            struct Clear<'a>(&'a IstanbulBackend);
            impl Drop for Clear<'_> {
                fn drop(&mut self) {
                    *self.0.proposed_block_hash.lock().unwrap() = Hash::default();
                }
            }
            let _clear = Clear(&me);

            // post block into Istanbul engine
            let _ = me.istanbul_event_mux.post(RequestEvent { proposal: block.clone() });
            loop {
                if stop.is_closed() {
                    return;
                }
                let ch = me.commit_ch.read().unwrap().clone();
                let received = ch.rx.lock().unwrap().recv_timeout(Duration::from_millis(20));
                match received {
                    // if the block hash and the hash from channel are the same,
                    // return the result. Otherwise, keep waiting the next hash.
                    Ok(result) => {
                        // Go's `select` sees the closed `stop` as soon as it closes; this loop
                        // polls, so a stop that preceded the commit is honoured here.
                        if stop.is_closed() {
                            return;
                        }
                        if block.hash() == result.hash() {
                            let _ = results.send(result);
                            return;
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    // the channel was replaced by Start: keep reading the new one
                    Err(RecvTimeoutError::Disconnected) => std::thread::sleep(Duration::from_millis(20)),
                }
            }
        });
        Ok(())
    }

    /// Go `SealHash`: returns the hash of a block prior to it being sealed.
    fn seal_hash(&self, header: &Header) -> Hash {
        self.engine_for_block_number(Some(&header.number)).seal_hash(header)
    }

    /// Go `CalcDifficulty`: returns the difficulty that a new block should have.
    fn calc_difficulty(&self, chain: &dyn ChainHeaderReader, time: u64, parent: &Header) -> U256 {
        self.engine_for_block_number(Some(&parent.number)).calc_difficulty(chain, time, parent)
    }

    /// Go `APIs`: returns the RPC APIs this consensus engine provides.
    fn apis(&self, chain: Arc<dyn ChainHeaderReader>) -> Vec<quorum_rpc::Api> {
        vec![quorum_rpc::Api {
            namespace: "istanbul".to_string(),
            version: "1.0".to_string(),
            service: crate::api::Api::new(chain, self.me()).service(),
            public: true,
        }]
    }

    /// Go `Protocol`.
    fn protocol(&self) -> Protocol {
        quorum_consensus::istanbul_protocol()
    }

    /// Go `Close`.
    fn close(&self) -> Result<(), Error> {
        Ok(())
    }
}

// ----------------------------------------------------------------- consensus.Istanbul

impl Istanbul for IstanbulBackend {
    /// Go `Start`: implements consensus.Istanbul.Start.
    fn start(
        &self,
        chain: Arc<dyn ChainHeaderReader>,
        current_block: Box<dyn Fn() -> Arc<Block> + Send + Sync>,
        has_bad_block: HasBadBlockFn,
    ) -> Result<(), Error> {
        let mut started = self.core_started.write().unwrap();
        if *started {
            return Err(ERR_STARTED_ENGINE());
        }
        // clear previous data
        *self.proposed_block_hash.lock().unwrap() = Hash::default();
        *self.commit_ch.write().unwrap() = CommitChan::new();

        self.attach_chain(chain, current_block, has_bad_block);

        if self.is_qbft_consensus() {
            log::info!("start QBFT");
            self.start_qbft()?;
        } else {
            log::info!("start IBFT");
            self.start_ibft()?;
        }
        *started = true;
        Ok(())
    }

    /// Go `Stop`: implements consensus.Istanbul.Stop.
    fn stop(&self) -> Result<(), Error> {
        let mut started = self.core_started.write().unwrap();
        if !*started {
            return Err(ERR_STOPPED_ENGINE());
        }
        self.stop_core()?;
        *started = false;
        Ok(())
    }
}

// -------------------------------------------------------------------------- handler.go

impl Handler for IstanbulBackend {
    /// Go `NewChainHead`: implements consensus.Handler.NewChainHead.
    fn new_chain_head(&self) -> Result<(), Error> {
        let started = self.core_started.read().unwrap();
        if !*started {
            return Err(ERR_STOPPED_ENGINE());
        }
        let _ = self.istanbul_event_mux.post(FinalCommittedEvent {});
        Ok(())
    }

    /// Go `HandleMsg`: implements consensus.Handler.HandleMsg. Go returns `(handled, err)`:
    /// every error it returns comes with `handled == true`, so `Err(e)` is `(true, e)`.
    fn handle_msg(&self, addr: Address, msg: Msg) -> Result<bool, Error> {
        let started = self.core_started.write().unwrap();
        if crate::qbft_types::message_codes().contains(&msg.code) || msg.code == ISTANBUL_MSG {
            if !*started {
                return Err(ERR_STOPPED_ENGINE());
            }
            let (data, hash) = self.decode(&msg).map_err(|_| ERR_DECODE_FAILED())?;
            // Mark peer's message
            let m: Arc<Mutex<Lru<Hash, bool>>> = {
                let mut recent = self.recent_messages.lock().unwrap();
                match recent.get(&addr).cloned() {
                    Some(m) => m,
                    None => {
                        let m = Arc::new(Mutex::new(Lru::new(INMEMORY_MESSAGES)));
                        recent.add(addr, m.clone());
                        m
                    }
                }
            };
            m.lock().unwrap().add(hash, true);

            // Mark self known message
            {
                let mut known = self.known_messages.lock().unwrap();
                if known.get(&hash).is_some() {
                    return Ok(true);
                }
                known.add(hash, true);
            }
            let _ = self.istanbul_event_mux.post(MessageEvent { code: msg.code, payload: data });
            return Ok(true);
        }
        let core = self.core.lock().unwrap().clone();
        if msg.code == NEW_BLOCK_MSG {
            if let Some(core) = core {
                if core.is_proposer() {
                    // eth.NewBlockMsg: import cycle
                    log::debug!("BFT: received NewBlockMsg size={} sender={addr:?}", msg.size);
                    // this has to be same as eth/protocol.go#newBlockData as we are reading NewBlockMsg
                    let mut buf: &[u8] = &msg.payload;
                    let request = (|| -> quorum_rlp::Result<Block> {
                        let mut l = quorum_rlp::ListDecoder::new(&mut buf)?;
                        let block: Block = l.next()?;
                        let _td: U256 = l.next()?;
                        l.finish()?;
                        Ok(block)
                    })();
                    let new_requested_block = match request {
                        Ok(b) => b,
                        Err(e) => {
                            log::error!("BFT: unable to decode the NewBlockMsg error={e}");
                            return Ok(false);
                        }
                    };
                    if new_requested_block.header_ref().mix_digest == ISTANBUL_DIGEST && core.is_current_proposal(&new_requested_block.hash()) {
                        log::debug!("BFT: block already proposed hash={:?}", new_requested_block.hash());
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }

    /// Go `SetBroadcaster`: implements consensus.Handler.SetBroadcaster.
    fn set_broadcaster(&self, b: Arc<dyn Broadcaster>) {
        *self.broadcaster.write().unwrap() = Some(b);
    }
}

impl IstanbulBackend {
    /// Go `VerifySeal`: checks whether the crypto seal on a header is valid according to the
    /// consensus rules of the given engine.
    pub fn verify_seal(&self, chain: &dyn ChainHeaderReader, header: &Header) -> Result<(), Error> {
        // get parent header and ensure the signer is in parent's validator set
        let number = header.number.as_limbs()[0];
        if number == 0 {
            return Err(ERR_UNKNOWN_BLOCK());
        }
        // Retrieve the snapshot needed to verify this header and cache it
        let snap = self.snapshot(chain, number - 1, header.parent_hash, &[])?;
        self.engine_for_block_number(Some(&header.number)).verify_seal(chain, header, &snap.val_set)
    }

    /// Go `decode`: the payload of a message and its RLP hash.
    fn decode(&self, msg: &Msg) -> Result<(Vec<u8>, Hash), Error> {
        let data: Vec<u8> = if self.is_qbft_consensus() {
            // QBFT messages are sent raw
            let mut data = vec![0u8; msg.size as usize];
            if msg.payload.len() < data.len() {
                return Err(ERR_PAYLOAD_READ_FAILED());
            }
            let n = data.len();
            data.copy_from_slice(&msg.payload[..n]);
            data
        } else {
            msg.decode::<Vec<u8>>().map_err(|_| ERR_DECODE_FAILED())?
        };
        let hash = rlp_hash(&data);
        Ok((data, hash))
    }

    // ----------------------------------------------------------------- API helpers

    /// The candidates the node is voting on (Go `api.backend.candidates`).
    pub fn candidates(&self) -> HashMap<Address, bool> {
        self.candidates.read().unwrap().clone()
    }

    pub fn propose(&self, address: Address, authorize: bool) {
        self.candidates.write().unwrap().insert(address, authorize);
    }

    pub fn discard(&self, address: &Address) {
        self.candidates.write().unwrap().remove(address);
    }

    /// Go `Signers` of the engine of the header's block.
    pub fn signers(&self, header: &Header) -> Result<Vec<Address>, Error> {
        self.engine_for_block_number(Some(&header.number)).signers(header)
    }
}

/// `rand.Intn(n)`.
fn rand_below(n: usize) -> usize {
    use std::hash::{BuildHasher, Hasher};
    let r = std::collections::hash_map::RandomState::new().build_hasher().finish();
    (r % n as u64) as usize
}

fn clone_snapshot(s: &Snapshot) -> Snapshot {
    Snapshot { epoch: s.epoch, number: s.number, hash: s.hash, votes: s.votes.clone(), tally: s.tally.clone(), val_set: s.val_set.clone() }
}

/// Go `Sign`: `crypto.Sign(crypto.Keccak256(data), privateKey)`.
fn sign_data(key: &PrivateKey, address: Address, data: &[u8]) -> Result<Vec<u8>, Error> {
    let hash = keccak256(data);
    let sig = quorum_crypto::sign(&hash.0, key).map_err(Error::other)?;
    crate::common::remember_self_signature(hash, &sig, address);
    Ok(sig.to_vec())
}
