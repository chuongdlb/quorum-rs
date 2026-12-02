//! Port of `miner/miner.go`: the miner creates blocks and searches for proof-of-work values.

use crate::worker::{EngineSet, IsLocalBlock, Worker};
use crate::{Backend, Config};
use quorum_common::Address;
use quorum_core::events::NewMinedBlockEvent;
use quorum_params::{ChainConfig, MAXIMUM_EXTRA_DATA_SIZE};
use quorum_state::StateDb;
use quorum_types::{Block, Log, PrivateStateIdentifier};
use std::rc::Rc;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The downloader events the miner reacts to (Go `downloader.StartEvent`, `DoneEvent` and
/// `FailedEvent`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloaderEvent {
    Start,
    Done,
    Failed,
}

enum Msg {
    Downloader(DownloaderEvent),
    Start(Address),
    Stop,
    Exit,
}

/// Miner creates blocks and searches for proof-of-work values.
pub struct Miner {
    worker: Arc<Worker>,
    engines: EngineSet,
    pow: Option<Arc<dyn Fn() -> f64 + Send + Sync>>,
    coinbase: Arc<Mutex<Address>>,
    tx: Sender<Msg>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Miner {
    pub fn new(eth: &dyn Backend, config: Config, chain_config: Arc<ChainConfig>, engines: EngineSet, is_local_block: Option<IsLocalBlock>) -> Miner {
        let worker = Arc::new(Worker::new(config, chain_config, engines.clone(), eth, is_local_block, true));
        let coinbase = Arc::new(Mutex::new(Address::default()));
        let (tx, rx) = channel::<Msg>();
        let w = worker.clone();
        let cb = coinbase.clone();
        let thread = std::thread::spawn(move || update(w, cb, rx));
        Miner { worker, engines, pow: None, coinbase, tx, thread: Mutex::new(Some(thread)) }
    }

    /// The hashrate source of a proof-of-work engine (`engine.(consensus.PoW)`).
    pub fn with_hashrate(mut self, f: Arc<dyn Fn() -> f64 + Send + Sync>) -> Miner {
        self.pow = Some(f);
        self
    }

    /// The downloader reports its progress here (Go: the event mux).
    pub fn post_downloader_event(&self, ev: DownloaderEvent) {
        let _ = self.tx.send(Msg::Downloader(ev));
    }

    pub fn start(&self, coinbase: Address) {
        let _ = self.tx.send(Msg::Start(coinbase));
    }

    pub fn stop(&self) {
        let _ = self.tx.send(Msg::Stop);
    }

    pub fn close(&self) {
        let _ = self.tx.send(Msg::Exit);
        if let Some(t) = self.thread.lock().unwrap().take() {
            let _ = t.join();
        }
    }

    pub fn mining(&self) -> bool {
        self.worker.is_running()
    }

    pub fn hashrate(&self) -> u64 {
        match &self.pow {
            Some(f) => f() as u64,
            None => 0,
        }
    }

    pub fn set_extra(&self, extra: &[u8]) -> Result<(), String> {
        if extra.len() as u64 > MAXIMUM_EXTRA_DATA_SIZE {
            return Err(format!("extra exceeds max length. {} > {}", extra.len(), MAXIMUM_EXTRA_DATA_SIZE));
        }
        self.worker.set_extra(extra.to_vec());
        Ok(())
    }

    /// SetRecommitInterval sets the interval for sealing work resubmitting.
    pub fn set_recommit_interval(&self, interval: Duration) {
        self.worker.set_recommit_interval(interval);
    }

    /// Pending returns the currently pending block and associated state.
    pub fn pending(&self, psi: &PrivateStateIdentifier) -> Option<(Arc<Block>, Rc<StateDb>, Rc<StateDb>)> {
        self.worker.pending(psi)
    }

    /// PendingBlock returns the currently pending block.
    ///
    /// Note, to access both the pending block and the pending state simultaneously, please use
    /// Pending(), as the pending state can change between multiple method calls
    pub fn pending_block(&self) -> Option<Arc<Block>> {
        self.worker.pending_block()
    }

    pub fn set_etherbase(&self, addr: Address) {
        *self.coinbase.lock().unwrap() = addr;
        self.worker.set_etherbase(addr);
    }

    /// EnablePreseal turns on the preseal mining feature. It's enabled by default.
    pub fn enable_preseal(&self) {
        self.worker.enable_preseal();
    }

    /// DisablePreseal turns off the preseal mining feature. It's necessary for some fake
    /// consensus engine which can seal blocks instantaneously.
    pub fn disable_preseal(&self) {
        self.worker.disable_preseal();
    }

    /// SubscribePendingLogs starts delivering logs from pending transactions.
    pub fn subscribe_pending_logs(&self) -> (std::sync::mpsc::Receiver<Vec<Log>>, quorum_core::feed::Subscription<Vec<Log>>) {
        self.worker.pending_logs_feed().subscribe()
    }

    /// The feed of the blocks this miner sealed (Go: `core.NewMinedBlockEvent` on the mux).
    pub fn subscribe_mined_blocks(&self) -> (std::sync::mpsc::Receiver<NewMinedBlockEvent>, quorum_core::feed::Subscription<NewMinedBlockEvent>) {
        self.worker.mined_block_feed().subscribe()
    }

    /// The address mining rewards go to (`miner.coinbase`).
    pub fn coinbase(&self) -> Address {
        *self.coinbase.lock().unwrap()
    }

    pub fn worker(&self) -> &Arc<Worker> {
        &self.worker
    }

    pub fn engines(&self) -> &EngineSet {
        &self.engines
    }
}

/// update keeps track of the downloader events. Please be aware that this is a one shot type of
/// update loop. It's entered once and as soon as `Done` or `Failed` has been broadcasted the
/// events are unregistered and the loop is exited. This to prevent a major security vuln where
/// external parties can DOS you with blocks and halt your mining operation for as long as the
/// DOS continues.
fn update(worker: Arc<Worker>, coinbase: Arc<Mutex<Address>>, rx: std::sync::mpsc::Receiver<Msg>) {
    let mut should_start = false;
    let mut can_start = true;
    let mut listening = true; // the downloader subscription
    let set_etherbase = |w: &Worker, c: &Mutex<Address>| {
        let a = *c.lock().unwrap();
        w.set_etherbase(a);
    };
    for msg in rx {
        match msg {
            Msg::Downloader(ev) => {
                if !listening {
                    continue;
                }
                match ev {
                    DownloaderEvent::Start => {
                        let was_mining = worker.is_running();
                        worker.stop();
                        can_start = false;
                        if was_mining {
                            // Resume mining after sync was finished
                            should_start = true;
                            log::info!("Mining aborted due to sync");
                        }
                    }
                    DownloaderEvent::Failed => {
                        can_start = true;
                        if should_start {
                            set_etherbase(&worker, &coinbase);
                            worker.start();
                        }
                    }
                    DownloaderEvent::Done => {
                        can_start = true;
                        if should_start {
                            set_etherbase(&worker, &coinbase);
                            worker.start();
                        }
                        // Stop reacting to downloader events
                        listening = false;
                    }
                }
            }
            Msg::Start(addr) => {
                *coinbase.lock().unwrap() = addr;
                worker.set_etherbase(addr);
                if can_start {
                    worker.start();
                }
                should_start = true;
            }
            Msg::Stop => {
                should_start = false;
                worker.stop();
            }
            Msg::Exit => {
                worker.close();
                return;
            }
        }
    }
}
