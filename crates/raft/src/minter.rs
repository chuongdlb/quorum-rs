//! Port of `raft/minter.go`: block creation on the raft leader.
//!
//! The minter builds blocks on top of the speculative chain (blocks it minted that raft has not
//! yet committed), signs them with the node key in `Header.Extra` and posts them as
//! `NewMinedBlockEvent`; the protocol manager proposes them to raft. Blocks are applied to the
//! chain only when raft commits them.

use crate::speculative_chain::{AddressTxes, SpeculativeChain};
use quorum_common::{Address, Hash, U256};
use quorum_consensus::ethash::{accumulate_rewards, calc_difficulty};
use quorum_core::blockchain::BlockChain;
use quorum_core::error::Error as CoreError;
use quorum_core::events::{ChainHeadEvent, NewMinedBlockEvent, NewTxsEvent};
use quorum_core::evm::ChainContext;
use quorum_core::feed::{Feed, Subscription};
use quorum_core::gaspool::GasPool;
use quorum_core::state_processor::apply_transaction;
use quorum_core::tx_pool::TxPool;
use quorum_crypto::PrivateKey;
use quorum_params::ChainConfig;
use quorum_state::StateDb;
use quorum_types::{make_signer, Block, Header, Log, Receipt, Transaction, TransactionsByPriceAndNonce};
use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, sync_channel, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// `extraVanity`: fixed number of extra-data prefix bytes reserved for arbitrary signer vanity
pub const EXTRA_VANITY: usize = 32;

/// `InvalidRaftOrdering`
pub struct InvalidRaftOrdering {
    /// Current head of the chain
    pub head_block: Arc<Block>,
    /// New block that should point to the head, but doesn't
    pub invalid_block: Arc<Block>,
}

/// `eth.CalcGasLimit` of the Ethereum service.
pub type CalcGasLimitFn = Arc<dyn Fn(&Block) -> u64 + Send + Sync>;

pub struct MinterParams {
    pub config: Arc<ChainConfig>,
    pub chain: Arc<BlockChain>,
    pub tx_pool: Arc<TxPool>,
    pub block_time: Duration,
    /// `etherbase` (only used from the block on which the gas price is enabled)
    pub coinbase: Address,
    pub node_key: PrivateKey,
    pub raft_id: u16,
    pub calc_gas_limit: CalcGasLimitFn,
    /// `ConsensusServicePendingLogsFeed`
    pub pending_logs: Option<Arc<Feed<Vec<Log>>>>,
}

/// `shouldMine`: a ring channel of size one.
#[derive(Default)]
struct Signal {
    flag: Mutex<bool>,
    cv: Condvar,
}

impl Signal {
    fn notify(&self) {
        *self.flag.lock().unwrap() = true;
        self.cv.notify_all();
    }
    /// Waits for a request and consumes it; false when `quit` is set.
    fn wait(&self, quit: &AtomicBool) -> bool {
        let mut g = self.flag.lock().unwrap();
        loop {
            if quit.load(Ordering::SeqCst) {
                return false;
            }
            if *g {
                *g = false;
                return true;
            }
            g = self.cv.wait_timeout(g, Duration::from_millis(100)).unwrap().0;
        }
    }
}

enum Ev {
    Head(ChainHeadEvent),
    Txs,
    Invalid(InvalidRaftOrdering),
}

pub struct Minter {
    p: MinterParams,
    /// `mu` guarding the speculative chain (held for the whole of `mintNewBlock`)
    spec: Mutex<SpeculativeChain>,
    minting: AtomicBool,
    should_mine: Signal,
    invalid_tx: SyncSender<InvalidRaftOrdering>,
    mined: Feed<NewMinedBlockEvent>,
    quit: AtomicBool,
    threads: Mutex<Vec<JoinHandle<()>>>,
    subs: Mutex<(Option<Subscription<ChainHeadEvent>>, Option<Subscription<NewTxsEvent>>)>,
}

impl Minter {
    /// `newMinter`
    pub fn new(p: MinterParams) -> Arc<Minter> {
        let (invalid_tx, invalid_rx) = sync_channel::<InvalidRaftOrdering>(1);
        let m = Arc::new(Minter {
            p,
            spec: Mutex::new(SpeculativeChain::new()),
            minting: AtomicBool::new(false),
            should_mine: Signal::default(),
            invalid_tx,
            mined: Feed::new(),
            quit: AtomicBool::new(false),
            threads: Mutex::new(Vec::new()),
            subs: Mutex::new((None, None)),
        });
        m.spec.lock().unwrap().clear(m.p.chain.current_block());

        let (ev_tx, ev_rx) = channel::<Ev>();
        let mut threads = Vec::new();
        // chainHeadChan, txPreChan and invalidRaftOrderingChan are selected in one event loop
        if let Some((rx, sub)) = m.p.chain.subscribe_chain_head_event() {
            m.subs.lock().unwrap().0 = Some(sub);
            threads.push(forward(rx, ev_tx.clone(), Ev::Head));
        }
        if let Some((rx, sub)) = m.p.tx_pool.subscribe_new_txs_event() {
            m.subs.lock().unwrap().1 = Some(sub);
            threads.push(forward(rx, ev_tx.clone(), |_: NewTxsEvent| Ev::Txs));
        }
        {
            let ev_tx = ev_tx.clone();
            let quit = m.clone();
            threads.push(thread::Builder::new().name("raft-minter-invalid".into()).spawn(move || loop {
                match invalid_rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(e) => {
                        if ev_tx.send(Ev::Invalid(e)).is_err() {
                            return;
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        if quit.quit.load(Ordering::SeqCst) {
                            return;
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }).unwrap());
        }
        drop(ev_tx);
        let m2 = m.clone();
        threads.push(thread::Builder::new().name("raft-minter-events".into()).spawn(move || m2.event_loop(ev_rx)).unwrap());
        let m3 = m.clone();
        threads.push(thread::Builder::new().name("raft-minter-mint".into()).spawn(move || m3.minting_loop()).unwrap());
        *m.threads.lock().unwrap() = threads;
        m
    }

    /// The channel the protocol manager reports invalid raft orderings on.
    pub fn invalid_ordering_chan(&self) -> SyncSender<InvalidRaftOrdering> {
        self.invalid_tx.clone()
    }

    /// `mux.Subscribe(core.NewMinedBlockEvent{})`
    pub fn subscribe_mined_blocks(&self) -> (Receiver<NewMinedBlockEvent>, Subscription<NewMinedBlockEvent>) {
        self.mined.subscribe()
    }

    pub fn is_minting(&self) -> bool {
        self.minting.load(Ordering::SeqCst)
    }

    /// `start`
    pub fn start(&self) {
        self.minting.store(true, Ordering::SeqCst);
        self.request_minting();
    }

    /// `stop`
    pub fn stop(&self) {
        let mut spec = self.spec.lock().unwrap();
        spec.clear(self.p.chain.current_block());
        self.minting.store(false, Ordering::SeqCst);
    }

    /// Ends the minter's threads (Go lets the goroutines die with the process).
    pub fn shutdown(&self) {
        self.minting.store(false, Ordering::SeqCst);
        self.quit.store(true, Ordering::SeqCst);
        {
            let mut s = self.subs.lock().unwrap();
            if let Some(x) = s.0.take() {
                x.unsubscribe();
            }
            if let Some(x) = s.1.take() {
                x.unsubscribe();
            }
        }
        self.should_mine.cv.notify_all();
        let me = thread::current().id();
        let ts: Vec<JoinHandle<()>> = self.threads.lock().unwrap().drain(..).collect();
        for t in ts {
            if t.thread().id() != me {
                let _ = t.join();
            }
        }
    }

    /// `requestMinting`: notify the minting loop that minting should occur, if it's not already
    /// been requested. Idempotent if called multiple times before the minting occurs.
    pub fn request_minting(&self) {
        self.should_mine.notify();
    }

    /// The speculative chain, for tests.
    pub fn with_speculative_chain<R>(&self, f: impl FnOnce(&mut SpeculativeChain) -> R) -> R {
        f(&mut self.spec.lock().unwrap())
    }

    fn update_speculative_chain_per_new_head(&self, new_head_block: Arc<Block>) {
        self.spec.lock().unwrap().accept(new_head_block);
    }

    fn update_speculative_chain_per_invalid_ordering(&self, head_block: Arc<Block>, invalid_block: Arc<Block>) {
        let invalid_hash = invalid_block.hash();
        log::info!("Handling InvalidRaftOrdering invalid block={:x} current head={:x}", invalid_hash, head_block.hash());
        let mut spec = self.spec.lock().unwrap();
        // 1. if the block is not in our db, exit. someone else mined this.
        if !self.p.chain.has_block(&invalid_hash, invalid_block.number_u64()) {
            log::info!("Someone else mined invalid block; ignoring block={:x}", invalid_hash);
            return;
        }
        spec.unwind_from(invalid_hash, head_block);
    }

    fn event_loop(self: Arc<Self>, rx: Receiver<Ev>) {
        while let Ok(ev) = rx.recv() {
            match ev {
                Ev::Head(ev) => {
                    let new_head_block = ev.block;
                    if self.minting.load(Ordering::SeqCst) {
                        self.update_speculative_chain_per_new_head(new_head_block);
                        // TODO(bts): not sure if this is the place, but we're going to want to put an
                        // upper limit on our speculative mining chain length.
                        self.request_minting();
                    } else {
                        self.spec.lock().unwrap().set_head(new_head_block);
                    }
                }
                Ev::Txs => {
                    if self.minting.load(Ordering::SeqCst) {
                        self.request_minting();
                    }
                }
                Ev::Invalid(e) => self.update_speculative_chain_per_invalid_ordering(e.head_block, e.invalid_block),
            }
        }
    }

    /// `mintingLoop` with `throttle`: a block is guaranteed to be minted within `blockTime` of
    /// being requested, and we never mint a block more frequently than `blockTime`.
    fn minting_loop(self: Arc<Self>) {
        let mut last: Option<Instant> = None;
        while self.should_mine.wait(&self.quit) {
            if let Some(l) = last {
                let due = l + self.p.block_time;
                while Instant::now() < due {
                    if self.quit.load(Ordering::SeqCst) {
                        return;
                    }
                    thread::sleep((due - Instant::now()).min(Duration::from_millis(20)));
                }
            }
            last = Some(Instant::now());
            if self.minting.load(Ordering::SeqCst) {
                self.mint_new_block();
            }
        }
    }

    fn get_transactions(&self, spec: &SpeculativeChain) -> TransactionsByPriceAndNonce {
        let all_addr_txes = self.p.tx_pool.pending().unwrap_or_else(|e| panic!("{}", e));
        let addr_txes: AddressTxes = spec.without_proposed_txes(all_addr_txes);
        let signer = make_signer(&self.p.config, &self.p.chain.current_block().number());
        TransactionsByPriceAndNonce::new(signer, addr_txes)
    }

    /// `mintNewBlock`
    pub fn mint_new_block(&self) {
        let mut spec = self.spec.lock().unwrap();
        let mut work = match self.create_work(&spec) {
            Some(w) => w,
            None => return,
        };
        let mut transactions = self.get_transactions(&spec);
        let (committed_txes, public_receipts, logs) = work.commit_transactions(&mut transactions, &self.p.chain, &self.p.config);
        let tx_count = committed_txes.len();
        if tx_count == 0 {
            log::info!("Not minting a new block since there are no pending transactions");
            return;
        }

        let mut logs = logs;
        let mut header = work.header.clone();
        // commit state root after all state transitions.
        accumulate_rewards(&self.p.config, &work.public_state, &header, &[]);
        header.root = work.public_state.intermediate_root(self.p.config.is_eip158(&header.number));

        // update block hash since it is now available, but was not when the receipt/log of
        // individual transactions were created: (this is the hash of the header before the
        // seal is added to `Extra`, as in Go)
        let header_hash = header.hash();
        for l in &mut logs {
            l.block_hash = header_hash;
        }
        self.fire_pending_block_events(&logs);

        // Sign the block and build the extraSeal struct
        let extra_seal_bytes = self.build_extra_seal(&header_hash);
        // add vanity and seal to header
        // NOTE: leaving vanity blank for now as a space for any future data
        header.extra = vec![0u8; EXTRA_VANITY + extra_seal_bytes.len()];
        header.extra[EXTRA_VANITY..].copy_from_slice(&extra_seal_bytes);

        let block = Arc::new(Block::new(&header, &committed_txes, &[], &public_receipts, &mut quorum_trie::StackTrie::new(None)));
        log::info!("Generated next block block num={} num txes={}", block.number(), tx_count);

        let delete_empty_objects = self.p.config.is_eip158(&block.number());
        if let Err(e) = self.p.chain.commit_block_with_state(delete_empty_objects, &work.public_state, &work.private_state) {
            panic!("{}", e);
        }

        spec.extend(block.clone());
        self.mined.send(NewMinedBlockEvent { block: block.clone() });

        let elapsed = SystemTime::now().duration_since(UNIX_EPOCH + Duration::from_nanos(header.time)).unwrap_or_default();
        log::info!("🔨  Mined block number={} hash={} elapsed={:?}", block.number(), hex4(&block.hash()), elapsed);
    }

    /// Sends-off events asynchronously.
    fn fire_pending_block_events(&self, logs: &[Log]) {
        if let Some(f) = &self.p.pending_logs {
            f.send(logs.to_vec());
        }
    }

    /// `createWork` (assumes mu is held)
    fn create_work(&self, spec: &SpeculativeChain) -> Option<Work> {
        let parent = spec.head.clone().expect("speculative chain has a head");
        let tstamp = generate_nano_timestamp(&parent);

        // Quorum: If gas price is enabled on next block then set correct etherbase for reward.
        // Note that historically, quorum was setting coinbase to 0x0, so need to ensure this is
        // still the case if gas price is not enabled.
        let new_block_number = parent.number().wrapping_add(U256::from(1u64));
        let coinbase = if self.p.config.is_gas_price_enabled(&new_block_number) { self.p.coinbase } else { Address::default() };

        let header = Header {
            parent_hash: parent.hash(),
            number: new_block_number,
            difficulty: calc_difficulty(&self.p.config, tstamp as u64, &parent.header()),
            gas_limit: (self.p.calc_gas_limit)(&parent),
            gas_used: 0,
            coinbase,
            time: tstamp as u64,
            ..Default::default()
        };

        let (public_state, private_state_manager) = match self.p.chain.state_at(&parent.root()) {
            Ok(x) => x,
            Err(e) => panic!("failed to get parent state: {}", e),
        };
        let default_private_state = match private_state_manager.default_state() {
            Ok(s) => s,
            Err(e) => panic!("failed to get default private state: {}", e),
        };
        Some(Work { public_state, private_state: default_private_state, header, used_gas: Rc::new(Cell::new(0)) })
    }

    /// `buildExtraSeal`
    fn build_extra_seal(&self, header_hash: &Hash) -> Vec<u8> {
        build_extra_seal(header_hash, &self.p.node_key, self.p.raft_id)
    }
}

fn hex4(h: &Hash) -> String {
    h.as_bytes()[..4].iter().map(|b| format!("{:02x}", b)).collect()
}

fn forward<T: Send + 'static>(rx: Receiver<T>, tx: Sender<Ev>, f: impl Fn(T) -> Ev + Send + 'static) -> JoinHandle<()> {
    thread::Builder::new()
        .name("raft-minter-fwd".into())
        .spawn(move || {
            while let Ok(v) = rx.recv() {
                if tx.send(f(v)).is_err() {
                    return;
                }
            }
        })
        .unwrap()
}

/// `generateNanoTimestamp`
pub fn generate_nano_timestamp(parent: &Block) -> i64 {
    let parent_time = parent.time() as i64;
    let mut tstamp = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as i64).unwrap_or(0);
    if parent_time >= tstamp {
        // Each successive block needs to be after its predecessor.
        tstamp = parent_time + 1;
    }
    tstamp
}

/// `buildExtraSeal`: the RLP of `extraSeal{RaftId: hex(raftId) as ASCII, Signature}` where the
/// signature is over the header hash (computed before `Extra` is set).
pub fn build_extra_seal(header_hash: &Hash, node_key: &PrivateKey, raft_id: u16) -> Vec<u8> {
    // Sign the headerHash
    let sig: Vec<u8> = match quorum_crypto::sign(header_hash.as_bytes(), node_key) {
        Ok(s) => s.to_vec(),
        Err(e) => {
            log::warn!("Block sealing failed err={}", e);
            Vec::new()
        }
    };
    // build the extraSeal struct
    let raft_id_string = format!("{:x}", raft_id as u64);
    let mut out = Vec::new();
    quorum_rlp::encode_list(&mut out, |o| {
        quorum_rlp::Encodable::rlp_append(&raft_id_string.as_bytes().to_vec(), o);
        quorum_rlp::Encodable::rlp_append(&sig, o);
    });
    out
}

/// Current state information for building the next block
struct Work {
    public_state: Rc<StateDb>,
    private_state: Rc<StateDb>,
    header: Header,
    used_gas: Rc<Cell<u64>>,
}

impl Work {
    /// `commitTransactions`
    fn commit_transactions(
        &mut self,
        txes: &mut TransactionsByPriceAndNonce,
        bc: &Arc<BlockChain>,
        config: &Arc<ChainConfig>,
    ) -> (Vec<Arc<Transaction>>, Vec<Receipt>, Vec<Log>) {
        let mut all_logs: Vec<Log> = Vec::new();
        let mut committed_txes: Vec<Arc<Transaction>> = Vec::new();
        let mut public_receipts: Vec<Receipt> = Vec::new();

        let mut gp = GasPool::default();
        gp.add_gas(self.header.gas_limit);

        let mut tx_count = 0usize;
        loop {
            let tx = match txes.peek() {
                Some(t) => t.clone(),
                None => break,
            };
            self.public_state.prepare(tx.hash(), Hash::default(), tx_count);
            self.private_state.prepare(tx.hash(), Hash::default(), tx_count);

            match self.commit_transaction(&tx, bc, config, &mut gp) {
                Err(e) => {
                    log::info!("TX failed, will be removed hash={:x} err={}", tx.hash(), e);
                    txes.pop(); // skip rest of txes from this account
                }
                Ok((public_receipt, private_receipt)) => {
                    tx_count += 1;
                    committed_txes.push(tx.clone());
                    all_logs.extend(public_receipt.logs.iter().cloned());
                    public_receipts.push(public_receipt);
                    if let Some(pr) = private_receipt {
                        all_logs.extend(pr.logs.iter().cloned());
                    }
                    txes.shift();
                }
            }
        }
        (committed_txes, public_receipts, all_logs)
    }

    /// `commitTransaction`
    fn commit_transaction(&mut self, tx: &Arc<Transaction>, bc: &Arc<BlockChain>, config: &Arc<ChainConfig>, gp: &mut GasPool) -> Result<(Receipt, Option<Receipt>), CoreError> {
        let public_snapshot = self.public_state.snapshot();
        let private_snapshot = self.private_state.snapshot();

        let chain_ctx: Arc<dyn ChainContext> = bc.clone();
        let vm_conf = bc.vm_config().clone();
        let txn_start = Instant::now();

        // Note that raft minter doesn't care about private state etc: (the arguments are those of
        // the Go call: forceNonParty=false, privateStateRepo=nil, isInnerPrivateTxn=false)
        self.header.gas_used = self.used_gas.get();
        let r = apply_transaction(config, Some(&chain_ctx), None, gp, &self.public_state, &self.private_state, &self.header, tx, &self.used_gas, &vm_conf, false, None, false);
        match r {
            Err(e) => {
                self.public_state.revert_to_snapshot(public_snapshot);
                self.private_state.revert_to_snapshot(private_snapshot);
                Err(e)
            }
            Ok(x) => {
                self.header.gas_used = self.used_gas.get();
                quorum_log::emit_checkpoint(
                    quorum_log::TX_COMPLETED,
                    vec![
                        quorum_log::Value::Str("tx".into()),
                        quorum_log::Value::Str(format!("{:#x}", tx.hash())),
                        quorum_log::Value::Str("time".into()),
                        quorum_log::Value::Plain(format!("{:?}", txn_start.elapsed())),
                    ],
                );
                Ok(x)
            }
        }
    }
}

/// For tests: the transactions of a pending map as the minter sees them.
pub fn pending_len(m: &HashMap<Address, Vec<Arc<Transaction>>>) -> usize {
    m.values().map(|v| v.len()).sum()
}
