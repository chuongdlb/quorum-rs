//! Port of `ibft/core/testbackend_test.go` (the test `Backend`, `testSystem`) plus the helpers
//! of `core_test.go` (`makeBlock`, `newTestProposal`), `roundstate_test.go`
//! (`newTestRoundState`) and `preprepare_test.go` (`newTestPreprepare`).

use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;

use quorum_common::{Address, Hash, U256};
use quorum_consensus::Error;
use quorum_types::{Block, Header};

use crate::backend::{Backend, VerifyResult};
use crate::config::Config;
use crate::events::{EventMux, FinalCommittedEvent, MessageEvent, RequestEvent};
use crate::ibft_core::{new, new_round_state, Core, MessageSet, RoundState};
use crate::ibft_types::STATE_ACCEPT_REQUEST;
use crate::types::{Preprepare, Proposal, View};
use crate::validator::{new_set, ProposerPolicy, ValidatorSet};

/// Go `testCommittedMsgs`.
pub(super) struct TestCommittedMsgs {
    pub commit_proposal: Proposal,
    pub committed_seals: Vec<Vec<u8>>,
}

/// What Go's `testSystem.queuedMessage` and `quit` channels carry (one channel here, see
/// `listen`).
pub(super) enum Queued {
    Msg(MessageEvent),
    Quit,
}

/// Go `testSystemBackend`.
pub(super) struct TestSystemBackend {
    pub id: u64,
    pub engine: OnceLock<Arc<Core>>,
    /// Go `peers` (nil = `None`).
    pub peers: Option<ValidatorSet>,
    pub events: Arc<EventMux>,
    pub committed_msgs: Mutex<Vec<TestCommittedMsgs>>,
    /// The messages stored when Broadcast is called by core.
    pub sent_msgs: Mutex<Vec<Vec<u8>>>,
    pub address: Address,
    /// Go `sys.queuedMessage` (`None` for a backend outside a test system).
    queued_message: Option<Mutex<Sender<Queued>>>,
}

impl TestSystemBackend {
    /// Go `&testSystemBackend{events: new(event.TypeMux), peers: peers}` (outside a system).
    pub fn bare(peers: Option<ValidatorSet>) -> Arc<TestSystemBackend> {
        Arc::new(TestSystemBackend {
            id: 0,
            engine: OnceLock::new(),
            peers,
            events: EventMux::new(),
            committed_msgs: Mutex::new(Vec::new()),
            sent_msgs: Mutex::new(Vec::new()),
            address: Address::ZERO,
            queued_message: None,
        })
    }

    /// Go `backend.engine`.
    pub fn engine(&self) -> &Arc<Core> {
        self.engine.get().expect("engine set")
    }

    /// Go `NewRequest`.
    pub fn new_request(&self, request: Proposal) {
        let _ = self.events.post(RequestEvent { proposal: request });
    }

    /// Go `CheckValidatorSignature`: the signature is the signer's address.
    pub fn check_validator_signature(_data: &[u8], sig: &[u8]) -> Result<Address, Error> {
        Ok(Address::from_slice(sig))
    }

    fn enqueue(&self, code: u64, message: &[u8]) {
        log::info!("enqueuing a message... address={}", self.address);
        self.sent_msgs.lock().unwrap().push(message.to_vec());
        if let Some(q) = &self.queued_message {
            let _ = q.lock().unwrap().send(Queued::Msg(MessageEvent { code, payload: message.to_vec() }));
        }
    }
}

impl Backend for TestSystemBackend {
    fn address(&self) -> Address {
        self.address
    }

    /// Peers returns all connected peers.
    fn validators(&self, _proposal: &Proposal) -> ValidatorSet {
        self.peers.clone().expect("nil peers")
    }

    fn event_mux(&self) -> Arc<EventMux> {
        self.events.clone()
    }

    fn broadcast(&self, _val_set: &ValidatorSet, code: u64, payload: &[u8]) -> Result<(), Error> {
        self.enqueue(code, payload);
        Ok(())
    }

    fn gossip(&self, _val_set: &ValidatorSet, _code: u64, _payload: &[u8]) -> Result<(), Error> {
        log::warn!("not sign any data");
        Ok(())
    }

    fn commit(&self, proposal: &Proposal, seals: &[Vec<u8>], _round: &U256) -> Result<(), Error> {
        log::info!("commit message address={}", self.address);
        self.committed_msgs
            .lock()
            .unwrap()
            .push(TestCommittedMsgs { commit_proposal: proposal.clone(), committed_seals: seals.to_vec() });
        // fake new head events
        let _ = self.events.post(FinalCommittedEvent {});
        Ok(())
    }

    fn verify(&self, _proposal: &Proposal) -> VerifyResult {
        (Duration::ZERO, Ok(()))
    }

    fn sign(&self, _data: &[u8]) -> Result<Vec<u8>, Error> {
        log::info!("returning current backend address so that CheckValidatorSignature returns the same value");
        Ok(self.address.0.to_vec())
    }

    fn sign_without_hashing(&self, _data: &[u8]) -> Result<Vec<u8>, Error> {
        log::info!("returning current backend address so that CheckValidatorSignature returns the same value");
        Ok(self.address.0.to_vec())
    }

    fn check_signature(&self, _data: &[u8], _addr: &Address, _sig: &[u8]) -> Result<(), Error> {
        Ok(())
    }

    fn last_proposal(&self) -> (Option<Proposal>, Address) {
        let committed = self.committed_msgs.lock().unwrap();
        match committed.last() {
            Some(m) => (Some(m.commit_proposal.clone()), Address::ZERO),
            None => (Some(make_block(0)), Address::ZERO),
        }
    }

    /// Only block height 5 will return true.
    fn has_propsal(&self, _hash: &Hash, number: &U256) -> bool {
        *number == U256::from(5u64)
    }

    fn get_proposer(&self, _number: u64) -> Address {
        Address::ZERO
    }

    fn parent_validators(&self, _proposal: &Proposal) -> ValidatorSet {
        self.peers.clone().expect("nil peers")
    }

    fn has_bad_proposal(&self, _hash: &Hash) -> bool {
        false
    }

    fn close(&self) -> Result<(), Error> {
        Ok(())
    }

    fn is_qbft_consensus_at(&self, _block_number: &U256) -> bool {
        false
    }

    fn start_qbft_consensus(&self) -> Result<(), Error> {
        Ok(())
    }
}

/// Go `testSystem`.
pub(super) struct TestSystem {
    pub backends: Vec<Arc<TestSystemBackend>>,
    queued_tx: Sender<Queued>,
    queued_rx: Mutex<Option<Receiver<Queued>>>,
}

/// Go's `closer` returned by `Run`.
pub(super) struct Closer {
    backends: Vec<Arc<TestSystemBackend>>,
    core: bool,
    quit: Sender<Queued>,
    listener: Option<JoinHandle<()>>,
}

impl Closer {
    /// Go `testSystem.stop`.
    pub fn close(mut self) {
        let _ = self.quit.send(Queued::Quit);
        for b in &self.backends {
            if self.core {
                b.engine().stop().unwrap();
            }
        }
        if let Some(h) = self.listener.take() {
            let _ = h.join();
        }
    }
}

/// Go `generateValidators`: the addresses of `n` fresh secp256k1 keys.
pub(super) fn generate_validators(n: usize) -> Vec<Address> {
    (0..n).map(|_| quorum_crypto::pubkey_to_address(&quorum_crypto::generate_key().public_key())).collect()
}

/// Go `newTestValidatorSet`.
pub(super) fn new_test_validator_set(n: usize) -> ValidatorSet {
    new_set(&generate_validators(n), &ProposerPolicy::new_round_robin())
}

/// Go `NewTestSystemWithBackend` (FIXME in Go: int64 is needed for N and F).
pub(super) fn new_test_system_with_backend(n: u64, _f: u64) -> TestSystem {
    let addrs = generate_validators(n as usize);
    let (tx, rx) = channel();
    let config = Arc::new(Config::default());
    let mut backends = Vec::new();

    for i in 0..n {
        let vset = new_set(&addrs, &ProposerPolicy::new_round_robin());
        let address = vset.get_by_index(i).unwrap().address();
        let backend = Arc::new(TestSystemBackend {
            id: i,
            engine: OnceLock::new(),
            peers: Some(vset.clone()),
            events: EventMux::new(),
            committed_msgs: Mutex::new(Vec::new()),
            sent_msgs: Mutex::new(Vec::new()),
            address,
            queued_message: Some(Mutex::new(tx.clone())),
        });

        let core = new(backend.clone(), config.clone());
        {
            let mut s = core.lock();
            s.state = STATE_ACCEPT_REQUEST;
            s.current = Some(new_round_state(
                &View { round: U256::ZERO, sequence: U256::from(1u64) },
                &vset,
                Hash::ZERO,
                None,
                None,
                Some(Arc::new(|_: &Hash| false)),
            ));
            s.val_set = Some(vset);
            s.validate_fn = Some(Arc::new(TestSystemBackend::check_validator_signature));
        }
        let _ = backend.engine.set(core);
        backends.push(backend);
    }

    TestSystem { backends, queued_tx: tx, queued_rx: Mutex::new(Some(rx)) }
}

impl TestSystem {
    /// Go `Run`: starts the cores when `core` is set and the listener; returns the closer.
    pub fn run(&self, core: bool) -> Closer {
        for b in &self.backends {
            if core {
                b.engine().start().unwrap(); // start Istanbul core
            }
        }
        let rx = self.queued_rx.lock().unwrap().take().expect("Run called once");
        let backends = self.backends.clone();
        let listener = std::thread::spawn(move || listen(rx, backends));
        Closer { backends: self.backends.clone(), core, quit: self.queued_tx.clone(), listener: Some(listener) }
    }
}

/// Go `listen`: consumes messages from the queue and delivers each to every core (Go posts
/// each from a new goroutine; `post` does not block).
fn listen(rx: Receiver<Queued>, backends: Vec<Arc<TestSystemBackend>>) {
    while let Ok(q) = rx.recv() {
        match q {
            Queued::Quit => return,
            Queued::Msg(queued_message) => {
                log::info!("consuming a queue message...");
                for backend in &backends {
                    let _ = backend.events.post(queued_message.clone());
                }
            }
        }
    }
}

/// Go `makeBlock`.
pub(super) fn make_block(number: i64) -> Proposal {
    let header = Header {
        difficulty: U256::ZERO,
        number: U256::from(number as u64),
        gas_limit: 0,
        gas_used: 0,
        time: 0,
        ..Default::default()
    };
    Arc::new(Block::new_with_header(&header))
}

/// Go `newTestProposal`.
pub(super) fn new_test_proposal() -> Proposal {
    make_block(1)
}

/// Go `newTestPreprepare`.
pub(super) fn new_test_preprepare(v: &View) -> Preprepare {
    Preprepare { view: v.clone(), proposal: new_test_proposal() }
}

/// Go `newTestRoundState`.
pub(super) fn new_test_round_state(view: &View, validator_set: &ValidatorSet) -> RoundState {
    RoundState {
        round: view.round,
        sequence: view.sequence,
        preprepare: Some(new_test_preprepare(view)),
        prepares: MessageSet::new(validator_set.clone()),
        commits: MessageSet::new(validator_set.clone()),
        locked_hash: Hash::ZERO,
        pending_request: None,
        has_bad_proposal: Some(Arc::new(|_: &Hash| false)),
    }
}

/// Go `&core{...}` built by hand in the tests: a core on a backend outside a test system
/// (`config`, `current`, `valSet` as the test sets them).
pub(super) fn bare_core(backend: Arc<TestSystemBackend>) -> Arc<Core> {
    let core = new(backend.clone(), Arc::new(Config::default()));
    let _ = backend.engine.set(core.clone());
    core
}

pub(super) fn view(round: u64, sequence: u64) -> View {
    View { round: U256::from(round), sequence: U256::from(sequence) }
}
