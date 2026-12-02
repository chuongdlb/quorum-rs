//! The unit-test backend, modelled on Go `ibft/core/testbackend_test.go` (`testSystemBackend`)
//! but with real secp256k1 keys, so that the core's own signature checks run: `Sign` signs the
//! keccak256 of the data, `SignWithoutHashing` the data itself.

use std::any::TypeId;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use quorum_common::{keccak256, Address, Hash, U256};
use quorum_consensus::Error;
use quorum_crypto::PrivateKey;
use quorum_types::{Block, Header, QBFTExtra, ISTANBUL_DIGEST};

use crate::backend::{Backend, VerifyResult};
use crate::config::Config;
use crate::events::{AnyEvent, EventMux, FinalCommittedEvent, MessageEvent, RequestEvent, Subscription};
use crate::qbft_core::core::{Core, CoreState};
use crate::qbft_core::events::{BacklogEvent, TimeoutEvent};
use crate::qbft_core::roundchange::RoundChangeSet;
use crate::qbft_core::roundstate::RoundState;
use crate::qbft_core::types::{State, STATE_ACCEPT_REQUEST};
use crate::qbft_types::{Commit, Prepare, Preprepare, QbftMessage, RoundChange, SignedRoundChangePayload};
use crate::types::{Proposal, View};
use crate::validator::{new_set, ProposerPolicy, ValidatorSet};

pub(crate) fn u(n: u64) -> U256 {
    U256::from(n)
}

/// A deterministic private key (`seed` must be non-zero).
pub(crate) fn key(seed: u8) -> PrivateKey {
    quorum_crypto::to_ecdsa(&[seed; 32]).expect("valid test key")
}

pub(crate) fn key_address(k: &PrivateKey) -> Address {
    quorum_crypto::pubkey_to_address(&k.public_key())
}

/// Go `Backend.Sign`: the signature of keccak256(data).
pub(crate) fn sign(k: &PrivateKey, data: &[u8]) -> Vec<u8> {
    quorum_crypto::sign(&keccak256(data).0, k).expect("sign").to_vec()
}

/// A header with a QBFT extra (validators, round 0, no seals) and the Istanbul mix digest, so
/// that the block hash and `PrepareCommittedSeal` depend on the header contents.
pub(crate) fn make_header(number: u64, coinbase: Address, parent: Hash, validators: &[Address]) -> Header {
    let extra = QBFTExtra {
        vanity_data: vec![0u8; 32],
        validators: validators.to_vec(),
        vote: None,
        round: 0,
        committed_seal: Vec::new(),
    };
    Header {
        parent_hash: parent,
        coinbase,
        difficulty: U256::from(1u64),
        number: U256::from(number),
        gas_limit: 0,
        gas_used: 0,
        time: number,
        extra: quorum_rlp::encode(&extra),
        mix_digest: ISTANBUL_DIGEST,
        ..Default::default()
    }
}

/// Go `makeBlock` (with a QBFT extra, see [`make_header`]).
pub(crate) fn make_block(number: u64) -> Proposal {
    Arc::new(Block::new_with_header(&make_header(number, Address::default(), Hash::default(), &[])))
}

/// A block of the given number made by `coinbase` (distinct hashes per coinbase).
pub(crate) fn make_block_by(number: u64, coinbase: Address) -> Proposal {
    Arc::new(Block::new_with_header(&make_header(number, coinbase, Hash::default(), &[])))
}

#[derive(Clone)]
pub(crate) struct Committed {
    pub proposal: Proposal,
    pub seals: Vec<Vec<u8>>,
    pub round: U256,
}

/// Go `testSystemBackend`.
pub(crate) struct TestBackend {
    pub address: Address,
    pub key: PrivateKey,
    /// Go `peers` (returned by `Validators` and `ParentValidators`).
    pub peers: ValidatorSet,
    pub events: Arc<EventMux>,
    /// Go `committedMsgs`.
    pub committed: Mutex<Vec<Committed>>,
    /// Go `sentMsgs`: every broadcast `(code, payload)`.
    pub sent: Mutex<Vec<(u64, Vec<u8>)>>,
    pub gossiped: Mutex<Vec<(u64, Vec<u8>)>>,
    /// The error `Verify` returns (with its duration); `None`: the proposal is valid.
    pub verify_result: Mutex<Option<(Duration, Error)>>,
    /// The error `Commit` returns; `None`: success.
    pub commit_error: Mutex<Option<Error>>,
    /// Go `LastProposal` before anything was committed (`makeBlock(0)`).
    pub genesis: Proposal,
}

impl TestBackend {
    pub fn new(key: PrivateKey, peers: ValidatorSet) -> Arc<TestBackend> {
        Arc::new(TestBackend {
            address: key_address(&key),
            key,
            peers,
            events: EventMux::new(),
            committed: Mutex::new(Vec::new()),
            sent: Mutex::new(Vec::new()),
            gossiped: Mutex::new(Vec::new()),
            verify_result: Mutex::new(None),
            commit_error: Mutex::new(None),
            genesis: make_block(0),
        })
    }

    pub fn sent(&self) -> Vec<(u64, Vec<u8>)> {
        self.sent.lock().unwrap().clone()
    }

    /// The broadcast messages with the given code, decoded.
    pub fn sent_with_code(&self, code: u64) -> Vec<crate::qbft_types::Msg> {
        self.sent()
            .into_iter()
            .filter(|(c, _)| *c == code)
            .map(|(c, p)| crate::qbft_types::decode(c, &p).expect("decodable broadcast"))
            .collect()
    }
}

impl Backend for TestBackend {
    fn address(&self) -> Address {
        self.address
    }

    fn validators(&self, _proposal: &Proposal) -> ValidatorSet {
        self.peers.clone()
    }

    fn event_mux(&self) -> Arc<EventMux> {
        self.events.clone()
    }

    fn broadcast(&self, _val_set: &ValidatorSet, code: u64, payload: &[u8]) -> Result<(), Error> {
        self.sent.lock().unwrap().push((code, payload.to_vec()));
        Ok(())
    }

    fn gossip(&self, _val_set: &ValidatorSet, code: u64, payload: &[u8]) -> Result<(), Error> {
        self.gossiped.lock().unwrap().push((code, payload.to_vec()));
        Ok(())
    }

    fn commit(&self, proposal: &Proposal, seals: &[Vec<u8>], round: &U256) -> Result<(), Error> {
        if let Some(e) = self.commit_error.lock().unwrap().clone() {
            return Err(e);
        }
        self.committed.lock().unwrap().push(Committed { proposal: proposal.clone(), seals: seals.to_vec(), round: *round });
        // fake new head events
        let _ = self.events.post(FinalCommittedEvent {});
        Ok(())
    }

    fn verify(&self, _proposal: &Proposal) -> VerifyResult {
        match self.verify_result.lock().unwrap().clone() {
            None => (Duration::ZERO, Ok(())),
            Some((d, e)) => (d, Err(e)),
        }
    }

    fn sign(&self, data: &[u8]) -> Result<Vec<u8>, Error> {
        Ok(sign(&self.key, data))
    }

    fn sign_without_hashing(&self, data: &[u8]) -> Result<Vec<u8>, Error> {
        Ok(quorum_crypto::sign(data, &self.key).map_err(Error::other)?.to_vec())
    }

    fn check_signature(&self, _data: &[u8], _addr: &Address, _sig: &[u8]) -> Result<(), Error> {
        Ok(())
    }

    fn last_proposal(&self) -> (Option<Proposal>, Address) {
        match self.committed.lock().unwrap().last() {
            Some(c) => (Some(c.proposal.clone()), Address::default()),
            None => (Some(self.genesis.clone()), Address::default()),
        }
    }

    /// Only block height 5 will return true (as in Go).
    fn has_propsal(&self, _hash: &Hash, number: &U256) -> bool {
        *number == U256::from(5u64)
    }

    fn get_proposer(&self, _number: u64) -> Address {
        Address::default()
    }

    fn parent_validators(&self, _proposal: &Proposal) -> ValidatorSet {
        self.peers.clone()
    }

    fn has_bad_proposal(&self, _hash: &Hash) -> bool {
        false
    }

    fn close(&self) -> Result<(), Error> {
        Ok(())
    }

    fn is_qbft_consensus_at(&self, _block_number: &U256) -> bool {
        true
    }

    fn start_qbft_consensus(&self) -> Result<(), Error> {
        Ok(())
    }
}

/// A core of an `n`-validator system (Go `NewTestSystemWithBackend` for one backend): the
/// validators have keys `1..=n`, the core belongs to the validator at index `index` of the
/// (sorted) validator set, and the core is put at view {round 0, sequence 1} in
/// `StateAcceptRequest` without starting its handler.
pub(crate) struct TestCore {
    pub core: Arc<Core>,
    pub backend: Arc<TestBackend>,
    /// The keys of the validators in validator-set order.
    pub keys: Vec<PrivateKey>,
    pub val_set: ValidatorSet,
}

pub(crate) fn new_test_core(n: usize, index: usize) -> TestCore {
    new_test_core_with_config(n, index, Config::default())
}

pub(crate) fn new_test_core_with_config(n: usize, index: usize, config: Config) -> TestCore {
    let mut keys: Vec<PrivateKey> = (1..=n as u8).map(key).collect();
    let addrs: Vec<Address> = keys.iter().map(key_address).collect();
    let val_set = new_set(&addrs, &ProposerPolicy::new_round_robin());
    // keys in validator-set order
    keys.sort_by_key(|k| val_set.get_by_address(&key_address(k)).0);
    let backend = TestBackend::new(keys[index].clone(), val_set.clone());
    let core = Core::new(backend.clone(), Arc::new(config));
    {
        let mut st = core.lock_state();
        init_round(&core, &mut st, &val_set, 1, 0);
    }
    TestCore { core, backend, keys, val_set }
}

/// Sets the core to a fresh round state at the given view in `StateAcceptRequest`.
pub(crate) fn init_round(core: &Core, st: &mut CoreState, val_set: &ValidatorSet, seq: u64, round: u64) {
    st.state = STATE_ACCEPT_REQUEST;
    st.current = Some(RoundState::new(&View::new(u(round), u(seq)), val_set, None, None, None, None, None));
    st.round_change_set = Some(RoundChangeSet::new(val_set.clone()));
    core.set_val_set(val_set.clone());
    core.sync_pending_hash(st);
}

impl TestCore {
    pub fn addr(&self, i: usize) -> Address {
        key_address(&self.keys[i])
    }

    pub fn set_state(&self, s: State) {
        self.core.lock_state().state = s;
    }

    pub fn state(&self) -> State {
        self.core.lock_state().state
    }

    /// A subscription to everything the handler loop would receive.
    pub fn subscribe_all(&self) -> Subscription {
        self.backend.events.subscribe(&[
            TypeId::of::<RequestEvent>(),
            TypeId::of::<MessageEvent>(),
            TypeId::of::<BacklogEvent>(),
            TypeId::of::<TimeoutEvent>(),
            TypeId::of::<FinalCommittedEvent>(),
        ])
    }

    /// Delivers an encoded message as the handler does for a `MessageEvent`.
    pub fn handle(&self, code: u64, payload: &[u8]) -> Result<(), Error> {
        let mut st = self.core.lock_state();
        self.core.handle_encoded_msg(&mut st, code, payload)
    }

    /// The PREPARE of validator `i` for the given view and digest, signed and encoded.
    pub fn prepare(&self, i: usize, seq: u64, round: u64, digest: Hash) -> Vec<u8> {
        let mut p = Prepare::new(u(seq), u(round), digest);
        p.set_signature(sign(&self.keys[i], &p.encode_payload_for_signing()));
        quorum_rlp::encode(&p)
    }

    /// The signed PREPARE value (source set) of validator `i`.
    pub fn prepare_msg(&self, i: usize, seq: u64, round: u64, digest: Hash) -> Prepare {
        let mut p = Prepare::new(u(seq), u(round), digest);
        p.set_signature(sign(&self.keys[i], &p.encode_payload_for_signing()));
        p.set_source(self.addr(i));
        p
    }

    /// The COMMIT of validator `i` (with a real commit seal for `proposal` at `round`).
    pub fn commit(&self, i: usize, seq: u64, round: u64, proposal: &Proposal) -> Vec<u8> {
        let seal_digest = crate::qbft_core::prepare_committed_seal(&proposal.header(), round as u32);
        let seal = quorum_crypto::sign(&seal_digest, &self.keys[i]).unwrap().to_vec();
        let mut c = Commit::new(u(seq), u(round), proposal.hash(), seal);
        c.set_signature(sign(&self.keys[i], &c.encode_payload_for_signing()));
        quorum_rlp::encode(&c)
    }

    /// The signed ROUND-CHANGE of validator `i`.
    pub fn round_change_msg(
        &self,
        i: usize,
        seq: u64,
        round: u64,
        prepared: Option<(u64, &Proposal)>,
        justification: Vec<Prepare>,
    ) -> RoundChange {
        let mut rc = match prepared {
            None => RoundChange::new(u(seq), u(round), None, None),
            Some((pr, pb)) => RoundChange::new(u(seq), u(round), Some(u(pr)), Some(pb)),
        };
        rc.set_signature(sign(&self.keys[i], &rc.encode_payload_for_signing()));
        rc.justification = justification;
        rc.set_source(self.addr(i));
        rc
    }

    pub fn round_change(&self, i: usize, seq: u64, round: u64, prepared: Option<(u64, &Proposal)>, justification: Vec<Prepare>) -> Vec<u8> {
        quorum_rlp::encode(&self.round_change_msg(i, seq, round, prepared, justification))
    }

    /// The signed PRE-PREPARE of validator `i` with the given justifications.
    pub fn preprepare(
        &self,
        i: usize,
        seq: u64,
        round: u64,
        proposal: &Proposal,
        rcs: Vec<SignedRoundChangePayload>,
        prepares: Vec<Prepare>,
    ) -> Vec<u8> {
        let mut p = Preprepare::new(u(seq), u(round), proposal.clone());
        p.set_signature(sign(&self.keys[i], &p.encode_payload_for_signing()));
        p.justification_round_changes = rcs;
        p.justification_prepares = prepares;
        quorum_rlp::encode(&p)
    }

    /// Index (in validator-set order) of the current proposer.
    pub fn proposer_index(&self) -> usize {
        let p = self.val_set.get_proposer().unwrap().address();
        self.val_set.get_by_address(&p).0 as usize
    }
}

/// Receives the next event within `timeout`.
pub(crate) fn recv_event(sub: &Subscription, timeout: Duration) -> Option<AnyEvent> {
    sub.chan().recv_timeout(timeout).ok()
}
