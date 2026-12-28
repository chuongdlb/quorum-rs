//! Ports of the Go tests of `consensus/istanbul/backend` (backend_test.go, engine_test.go,
//! handler_test.go, snapshot_test.go) over `quorum_core::BlockChain` and the threaded
//! istanbul cores.
//!
//! Differences from the Go tests, all forced by the Rust types:
//! * Go's `Seal` sends a nil block on its result channel when stopped; the Rust channel
//!   carries no nil, so "the nil block arrives" is "no block arrives".
//! * `engine.config` is shared and immutable, so the tests that assign it build the chain
//!   with the changed config instead.
//! * `p2p.Msg` payloads are plain byte vectors, so the "payload is restored" checks of the
//!   handler tests do not exist.
//! * `TestSaveAndLoad` compares the loaded snapshot with the stored one (Go compares the
//!   original with itself).

use std::any::TypeId;
use std::collections::BTreeMap;
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use quorum_common::{keccak256, Address, Hash, U256};
use quorum_consensus::{ChainHeaderReader, Engine, Handler, Istanbul, Signal, ERR_FUTURE_BLOCK, ERR_UNKNOWN_ANCESTOR};
use quorum_crypto::PrivateKey;
use quorum_p2p::message::Msg;
use quorum_types::{Block, Header, ISTANBUL_DIGEST, ISTANBUL_EXTRA_SEAL};

use super::backend_harness::*;
use crate::backend::Backend;
use crate::backend_snapshot::{Snapshot, Tally, Vote};
use crate::errors::*;
use crate::events::{downcast, RequestEvent};
use crate::qbft_engine::{apply_header_qbft_extra, write_validators, write_vote_fn};
use crate::types::Proposal;
use crate::utils::check_validator_signature;
use crate::validator::{new_set, ProposerPolicy};

/// Go `common.StringToHash` / `StringToAddress`: the bytes of the string, right aligned.
fn string_to_hash(s: &str) -> Hash {
    let mut h = Hash::default();
    let b = s.as_bytes();
    let n = b.len().min(32);
    h.0[32 - n..].copy_from_slice(&b[b.len() - n..]);
    h
}

fn string_to_address(s: &str) -> Address {
    let mut a = Address::default();
    let b = s.as_bytes();
    let n = b.len().min(20);
    a.0[20 - n..].copy_from_slice(&b[b.len() - n..]);
    a
}

// ------------------------------------------------------------------------ backend_test.go

/// Go `SimpleBackend` key: private key bb047e59...1cc1, address 0x70524d66...9ae6.
fn generate_private_key() -> PrivateKey {
    quorum_crypto::to_ecdsa(&hex::decode("bb047e5940b6d83354d9432db7c449ac8fca2248008aaa7271369880f9f11cc1").unwrap()).unwrap()
}

fn get_address() -> Address {
    Address::from_hex("0x70524d664ffe731100208a0154e556f9bb679ae6")
}

fn get_invalid_address() -> Address {
    Address::from_hex("0x9535b2e7faaba5288511d89341d94a38063a349b")
}

/// Go `newBackend`: a QBFT chain whose backend signs with the `SimpleBackend` key.
fn new_backend() -> Arc<crate::istanbul_backend::IstanbulBackend> {
    let (genesis, keys) = genesis_and_keys(1, true, 1);
    let mut config = crate::config::Config::default();
    config.test_qbft_block = Some(U256::ZERO);
    new_blockchain_with_key(&genesis, &keys, config, Some(generate_private_key())).1
}

#[test]
fn test_sign() {
    let b = new_backend();
    let data = b"Here is a string....";
    let sig = b.sign(data).unwrap();
    // Check signature recover
    let hash_data = keccak256(data);
    let pubkey = quorum_crypto::ecrecover(&hash_data.0, &sig).unwrap();
    let signer = Address::from_slice(&keccak256(&pubkey[1..]).0[12..]);
    assert_eq!(signer, get_address(), "address mismatch");
    b.stop().unwrap();
}

#[test]
fn test_check_signature() {
    let key = generate_private_key();
    let data = b"Here is a string....";
    let hash_data = keccak256(data);
    let sig = quorum_crypto::sign(&hash_data.0, &key).unwrap().to_vec();
    let b = new_backend();
    let a = get_address();
    Backend::check_signature(&*b, data, &a, &sig).expect("error mismatch: have error, want nil");
    let a = get_invalid_address();
    let err = Backend::check_signature(&*b, data, &a, &sig).unwrap_err();
    assert_eq!(err, ERR_INVALID_SIGNATURE(), "error mismatch");
    b.stop().unwrap();
}

/// Go `newTestValidatorSet`: the keys sorted by their checksummed address string.
fn new_test_validator_set(n: usize) -> (crate::validator::ValidatorSet, Vec<PrivateKey>) {
    let mut keys: Vec<PrivateKey> = (0..n).map(|i| test_key(900 + i as u64)).collect();
    let addrs: Vec<Address> = keys.iter().map(key_address).collect();
    let vset = new_set(&addrs, &ProposerPolicy::new_round_robin());
    keys.sort_by(|a, b| key_address(a).to_string().cmp(&key_address(b).to_string()));
    (vset, keys)
}

#[test]
fn test_check_validator_signature() {
    let (vset, keys) = new_test_validator_set(5);

    // 1. Positive test: sign with validator's key should succeed
    let data = b"dummy data";
    let hash_data = keccak256(data);
    for (i, k) in keys.iter().enumerate() {
        let sig = quorum_crypto::sign(&hash_data.0, k).unwrap().to_vec();
        // CheckValidatorSignature should succeed
        let addr = check_validator_signature(&vset, data, &sig).expect("error mismatch: have error, want nil");
        let validator = vset.get_by_index(i as u64).unwrap();
        assert_eq!(addr, validator.address(), "validator address mismatch");
    }

    // 2. Negative test: sign with any key other than validator's key should return error
    let key = test_key(12345);
    let sig = quorum_crypto::sign(&hash_data.0, &key).unwrap().to_vec();

    // CheckValidatorSignature should return ErrUnauthorizedAddress
    let err = check_validator_signature(&vset, data, &sig).unwrap_err();
    assert_eq!(err, crate::errors::ERR_UNAUTHORIZED_ADDRESS(), "error mismatch");
}

#[test]
fn test_commit() {
    let backend = new_backend();

    struct Case {
        expected_err: Option<quorum_consensus::Error>,
        expected_signature: Vec<Vec<u8>>,
    }
    let mut seal = vec![1u8];
    seal.extend(vec![0u8; ISTANBUL_EXTRA_SEAL - 1]);
    let cases = vec![
        // normal case
        Case { expected_err: None, expected_signature: vec![seal] },
        // invalid signature
        Case { expected_err: Some(ERR_INVALID_COMMITTED_SEALS()), expected_signature: vec![] },
    ];
    for test in cases {
        let (chain, engine) = new_block_chain(1, Some(0));
        let block = make_block_without_seal(&chain, &engine, &chain.genesis());
        let exp_block: Proposal = Arc::new(update_qbft_block(&block, engine.address()));

        *backend.proposed_block_hash.lock().unwrap() = exp_block.hash();
        let res = Backend::commit(&*backend, &exp_block, &test.expected_signature, &U256::ZERO);
        match (&res, &test.expected_err) {
            (Err(e), Some(want)) => assert_eq!(e, want, "error mismatch"),
            (Err(e), None) => panic!("error mismatch: have {e}, want nil"),
            (Ok(()), Some(want)) => panic!("error mismatch: have nil, want {want}"),
            (Ok(()), None) => {}
        }
        if test.expected_err.is_none() {
            let ch = backend.commit_ch.read().unwrap().clone();
            let result = ch.rx.lock().unwrap().recv_timeout(Duration::from_secs(10)).expect("timeout");
            assert_eq!(result.hash(), exp_block.hash(), "hash mismatch");
        }
        engine.stop().unwrap();
    }
    backend.stop().unwrap();
}

#[test]
fn test_get_proposer() {
    let (chain, engine) = new_block_chain(1, Some(0));
    let block = make_block(&chain, &engine, &chain.genesis());
    let (_, res) = chain.insert_chain(&[block]);
    res.expect("insert");
    let expected = Backend::get_proposer(&*engine, 1);
    let actual = engine.address();
    assert_eq!(actual, expected, "proposer mismatch");
    engine.stop().unwrap();
}

/// Go `TestQBFTTransitionDeadlock`: no deadlock when testQBFTBlock is 1.
#[test]
fn test_qbft_transition_deadlock() {
    let (done_tx, done_rx) = channel();
    std::thread::spawn(move || {
        let (chain, engine) = new_block_chain(1, Some(1));
        // Create an insert a new block into the chain.
        let block = make_block(&chain, &engine, &chain.genesis());
        let (_, res) = chain.insert_chain(&[block]);
        res.expect("Error inserting block");
        engine.new_chain_head().expect("Error posting NewChainHead Event");
        assert!(engine.is_qbft_consensus(), "IsQBFTConsensus() should return true after block insertion");
        let _ = engine.stop();
        let _ = done_tx.send(());
    });
    done_rx.recv_timeout(Duration::from_secs(60)).expect("Deadlock occurred during IBFT to QBFT transition");
}

#[test]
fn test_is_qbft_consensus() {
    let (chain, engine) = new_block_chain(1, Some(2));
    assert!(!engine.is_qbft_consensus(), "IsQBFTConsensus() should return false");

    // Create an insert a new block into the chain.
    let block = make_block(&chain, &engine, &chain.genesis());
    let (_, res) = chain.insert_chain(&[block.clone()]);
    res.expect("Error inserting block");
    engine.new_chain_head().expect("Error posting NewChainHead Event");

    let second_block = make_block(&chain, &engine, &block);
    let (_, res) = chain.insert_chain(&[second_block]);
    res.expect("Error inserting block");

    assert!(engine.is_qbft_consensus(), "IsQBFTConsensus() should return true after block insertion");
    let _ = engine.stop();
}

// ------------------------------------------------------------------------ engine_test.go

#[test]
fn test_ibft_prepare() {
    let (chain, engine) = new_block_chain(1, None);
    let mut header = make_header(&chain.genesis(), engine.config());
    engine.prepare(&*chain, &mut header).expect("error mismatch: have error, want nil");
    header.parent_hash = string_to_hash("1234567890");
    let err = engine.prepare(&*chain, &mut header).unwrap_err();
    assert_eq!(err, ERR_UNKNOWN_ANCESTOR, "error mismatch");
    engine.stop().unwrap();
}

#[test]
fn test_qbft_prepare() {
    let (chain, engine) = new_block_chain(1, Some(0));
    let mut header = make_header(&chain.genesis(), engine.config());
    engine.prepare(&*chain, &mut header).expect("error mismatch: have error, want nil");
    header.parent_hash = string_to_hash("1234567890");
    let err = engine.prepare(&*chain, &mut header).unwrap_err();
    assert_eq!(err, ERR_UNKNOWN_ANCESTOR, "error mismatch");
    engine.stop().unwrap();
}

#[test]
fn test_seal_stop_channel() {
    // Two validators: a single validator would commit its own proposal from another
    // goroutine, racing the test's stop signal; the test is about closing `stop` before
    // the seal completes.
    let (chain, engine) = new_block_chain(2, Some(0));
    let block = Arc::new(make_block_without_seal(&chain, &engine, &chain.genesis()));
    let stop = Signal::new();
    let event_sub = Backend::event_mux(&*engine).subscribe(&[TypeId::of::<RequestEvent>()]);
    let stop2 = stop.clone();
    let event_loop = std::thread::spawn(move || {
        let ev = event_sub.chan().recv().unwrap();
        assert!(downcast::<RequestEvent>(&ev).is_some(), "unexpected event comes");
        stop2.close();
        event_sub.unsubscribe();
    });
    let (tx, rx) = channel();
    engine.seal(chain.clone() as Arc<dyn ChainHeaderReader>, block, tx, stop).expect("error mismatch: have error, want nil");
    event_loop.join().unwrap();

    // Go: the nil block; here no block at all
    assert!(rx.recv_timeout(Duration::from_secs(3)).is_err(), "block mismatch: have a block, want nil");
    engine.stop().unwrap();
}

#[test]
fn test_seal_committed_other_hash() {
    let (chain, engine) = new_block_chain(1, Some(0));
    let block = make_block_without_seal(&chain, &engine, &chain.genesis());
    let other_block: Proposal = Arc::new(make_block_without_seal(&chain, &engine, &block));
    let mut expected_committed_seal = vec![1u8, 2, 3];
    expected_committed_seal.extend(vec![0u8; ISTANBUL_EXTRA_SEAL - 3]);

    let event_sub = Backend::event_mux(&*engine).subscribe(&[TypeId::of::<RequestEvent>()]);
    let stop = Signal::new();
    let (tx, rx) = channel();

    let e2 = engine.clone();
    // Like the Go goroutine this is never joined: when `stop` is closed before the sealing
    // delay has passed, no RequestEvent is ever posted.
    std::thread::spawn(move || {
        if let Ok(ev) = event_sub.chan().recv() {
            assert!(downcast::<RequestEvent>(&ev).is_some(), "unexpected event comes");
            Backend::commit(&*e2, &other_block, &[expected_committed_seal], &U256::ZERO).expect("commit");
            event_sub.unsubscribe();
        }
    });

    engine.seal(chain.clone() as Arc<dyn ChainHeaderReader>, Arc::new(block), tx, stop.clone()).expect("seal");

    // no block found, stop the sealing
    assert!(rx.try_recv().is_err(), "Wrong block found!");
    stop.close();

    assert!(rx.recv_timeout(Duration::from_secs(3)).is_err(), "Block not nil!");
    engine.stop().unwrap();
}

#[test]
fn test_seal_committed() {
    let (chain, engine) = new_block_chain(1, Some(0));
    let block = Arc::new(make_block_without_seal(&chain, &engine, &chain.genesis()));
    let expected_block = update_qbft_block(&block, engine.address());

    let (tx, rx) = channel();
    engine.seal(chain.clone() as Arc<dyn ChainHeaderReader>, block, tx, Signal::new()).expect("seal");

    let final_block = rx.recv_timeout(Duration::from_secs(10)).expect("sealed block");
    assert_eq!(final_block.hash(), expected_block.hash(), "hash mismatch");
    engine.stop().unwrap();
}

#[test]
fn test_verify_header() {
    let (chain, engine) = new_block_chain(1, Some(0));
    let verify = |h: &Header| engine.verify_header(&*chain, h, false);

    // istanbulcommon.ErrEmptyCommittedSeals case
    let block = make_block_without_seal(&chain, &engine, &chain.genesis());
    let block = update_qbft_block(&block, engine.address());
    assert_eq!(verify(&block.header()).unwrap_err(), ERR_EMPTY_COMMITTED_SEALS(), "error mismatch");

    // short extra data
    let mut header = block.header();
    header.extra = vec![];
    assert_eq!(verify(&header).unwrap_err(), ERR_INVALID_EXTRA_DATA_FORMAT(), "error mismatch");
    // incorrect extra format
    header.extra = b"0000000000000000000000000000000012300000000000000000000000000000000000000000000000000000000000000000".to_vec();
    assert_eq!(verify(&header).unwrap_err(), ERR_INVALID_EXTRA_DATA_FORMAT(), "error mismatch");

    // non zero MixDigest
    let block = make_block_without_seal(&chain, &engine, &chain.genesis());
    let mut header = block.header();
    header.mix_digest = string_to_hash("123456789");
    assert_eq!(verify(&header).unwrap_err(), ERR_INVALID_MIX_DIGEST(), "error mismatch");

    // invalid uncles hash
    let block = make_block_without_seal(&chain, &engine, &chain.genesis());
    let mut header = block.header();
    header.uncle_hash = string_to_hash("123456789");
    assert_eq!(verify(&header).unwrap_err(), ERR_INVALID_UNCLE_HASH(), "error mismatch");

    // invalid difficulty
    let block = make_block_without_seal(&chain, &engine, &chain.genesis());
    let mut header = block.header();
    header.difficulty = U256::from(2u64);
    assert_eq!(verify(&header).unwrap_err(), ERR_INVALID_DIFFICULTY(), "error mismatch");

    // invalid timestamp
    let block = make_block_without_seal(&chain, &engine, &chain.genesis());
    let mut header = block.header();
    header.time = chain.genesis().time() + (engine.config().get_config(&block.number()).block_period - 1);
    assert_eq!(verify(&header).unwrap_err(), ERR_INVALID_TIMESTAMP(), "error mismatch");

    // future block
    let block = make_block_without_seal(&chain, &engine, &chain.genesis());
    let mut header = block.header();
    header.time = now_unix() + 10;
    assert_eq!(verify(&header).unwrap_err(), ERR_FUTURE_BLOCK, "error mismatch");
    engine.stop().unwrap();

    // future block which is within AllowedFutureBlockTime
    let (chain, engine) = new_block_chain_with(1, Some(0), |c| c.allowed_future_block_time = 10);
    let block = make_block_without_seal(&chain, &engine, &chain.genesis());
    let mut header = block.header();
    header.time = now_unix() + 10;
    let res = engine.verify_header(&*chain, &header, false);
    assert!(res != Err(ERR_FUTURE_BLOCK), "error mismatch: have ErrFutureBlock, want not");
    engine.stop().unwrap();
}

fn now_unix() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
}

#[test]
fn test_verify_headers() {
    let (chain, engine) = new_block_chain(1, Some(0));
    let genesis = chain.genesis();

    // success case
    let size = 100;
    let mut blocks: Vec<Block> = Vec::new();
    for i in 0..size {
        let b = if i == 0 { make_block_without_seal(&chain, &engine, &genesis) } else { make_block_without_seal(&chain, &engine, &blocks[i - 1]) };
        blocks.push(update_qbft_block(&b, engine.address()));
    }
    let headers: Vec<Arc<Header>> = blocks.iter().map(|b| Arc::new(b.header())).collect();

    let allowed = |e: &quorum_consensus::Error| *e == ERR_EMPTY_COMMITTED_SEALS() || *e == ERR_INVALID_COMMITTED_SEALS() || *e == ERR_UNKNOWN_ANCESTOR;
    let collect = |headers: Vec<Arc<Header>>| -> (usize, usize) {
        let (_abort, results) = engine.verify_headers(chain.clone() as Arc<dyn ChainHeaderReader>, headers, Vec::new());
        let (mut n, mut unexpected) = (0, 0);
        while n < size {
            match results.recv_timeout(Duration::from_secs(2)) {
                Ok(Ok(())) => n += 1,
                Ok(Err(e)) => {
                    if !allowed(&e) {
                        unexpected += 1;
                    }
                    n += 1;
                }
                Err(_) => break,
            }
        }
        (n, unexpected)
    };
    assert_eq!(collect(headers.clone()), (size, 0));
    assert_eq!(collect(headers.clone()), (size, 0));

    // error header cases
    let mut bad = headers.clone();
    let mut h2 = (*bad[2]).clone();
    h2.number = U256::from(100u64);
    bad[2] = Arc::new(h2);
    assert_eq!(collect(bad), (size, 0), "unexpected error kinds");
    engine.stop().unwrap();
}

// ----------------------------------------------------------------------- handler_test.go

fn make_msg(code: u64, data: &Vec<u8>) -> Msg {
    Msg::new(code, quorum_rlp::encode(data))
}

#[test]
fn test_istanbul_message() {
    let (_chain, backend) = new_block_chain(1, None);

    // generate one msg
    let data = b"data1".to_vec();
    let hash = crate::utils::rlp_hash(&data);
    let msg = make_msg(crate::istanbul_backend::ISTANBUL_MSG, &data);
    let addr = string_to_address("address");

    // 1. this message should not be in cache
    // for peers
    assert!(backend.recent_messages.lock().unwrap().get(&addr).is_none(), "the cache of messages for this peer should be nil");
    // for self
    assert!(backend.known_messages.lock().unwrap().get(&hash).is_none(), "the cache of messages should be nil");

    // 2. this message should be in cache after we handle it
    backend.handle_msg(addr, msg).expect("handle message failed");
    // for peers
    let ms = backend.recent_messages.lock().unwrap().get(&addr).cloned().expect("the cache of messages for this peer cannot be nil");
    assert!(ms.lock().unwrap().get(&hash).is_some(), "the cache of messages for this peer cannot be found");
    // for self
    assert!(backend.known_messages.lock().unwrap().get(&hash).is_some(), "the cache of messages cannot be found");
    backend.stop().unwrap();
}

fn try_until_message_is_handled(backend: &crate::istanbul_backend::IstanbulBackend, addr: Address, msg: &Msg) -> Result<bool, quorum_consensus::Error> {
    let mut res = Ok(false);
    for _ in 0..5 {
        // make 5 tries if a little wait
        res = backend.handle_msg(addr, msg.clone());
        if let Ok(true) = res {
            return res;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    res
}

fn empty_block(header: Header) -> Block {
    Block::new(&header, &[], &[], &[], &mut quorum_trie::StackTrie::new(None))
}

fn build_arbitrary_p2p_new_block_message(invalid_msg: bool) -> (Block, Msg) {
    let arbitrary_block = empty_block(Header { number: U256::from(1u64), gas_limit: 0, mix_digest: ISTANBUL_DIGEST, ..Default::default() });
    let payload = if invalid_msg {
        {
            // rlp([ "invalid msg" ])
            let mut v = vec![0xcc, 0x8b];
            v.extend(b"invalid msg");
            v
        }
    } else {
        let mut out = Vec::new();
        quorum_rlp::encode_list(&mut out, |o| {
            quorum_rlp::Encodable::rlp_append(&arbitrary_block, o);
            quorum_rlp::Encodable::rlp_append(&U256::from(1u64), o);
        });
        out
    };
    (arbitrary_block, Msg::new(0x07, payload))
}

fn post_and_wait(backend: &crate::istanbul_backend::IstanbulBackend, block: Block) {
    let mux = Backend::event_mux(backend);
    let sub = mux.subscribe(&[TypeId::of::<RequestEvent>()]);
    let (tx, rx) = channel();
    let t = std::thread::spawn(move || {
        let _ = sub.chan().recv();
        let _ = tx.send(());
    });
    mux.post(RequestEvent { proposal: Arc::new(block) }).expect("post");
    rx.recv_timeout(Duration::from_secs(10)).expect("event");
    t.join().unwrap();
}

#[test]
fn test_handle_new_block_message_when_typical() {
    let (_chain, backend) = new_block_chain(1, None);
    let arbitrary_address = string_to_address("arbitrary");
    let (arbitrary_block, msg) = build_arbitrary_p2p_new_block_message(false);
    post_and_wait(&backend, arbitrary_block);

    let handled = try_until_message_is_handled(&backend, arbitrary_address, &msg).expect("expected message being handled successfully");
    assert!(handled, "expected message being handled but not");
    backend.stop().unwrap();
}

#[test]
fn test_handle_new_block_message_when_not_a_proposed_block() {
    let (_chain, backend) = new_block_chain(1, None);
    let arbitrary_address = string_to_address("arbitrary");
    let (_, msg) = build_arbitrary_p2p_new_block_message(false);
    post_and_wait(
        &backend,
        empty_block(Header { number: U256::from(1u64), root: string_to_hash("someroot"), gas_limit: 1, mix_digest: ISTANBUL_DIGEST, ..Default::default() }),
    );

    let handled = try_until_message_is_handled(&backend, arbitrary_address, &msg).expect("expected message being handled successfully");
    assert!(!handled, "expected message not being handled");
    backend.stop().unwrap();
}

#[test]
fn test_handle_new_block_message_when_fail_to_decode() {
    let (_chain, backend) = new_block_chain(1, None);
    let arbitrary_address = string_to_address("arbitrary");
    let (_, msg) = build_arbitrary_p2p_new_block_message(true);
    post_and_wait(&backend, empty_block(Header { number: U256::from(1u64), gas_limit: 1, mix_digest: ISTANBUL_DIGEST, ..Default::default() }));

    let handled = try_until_message_is_handled(&backend, arbitrary_address, &msg).expect("expected message being handled successfully");
    assert!(!handled, "expected message not being handled");
    backend.stop().unwrap();
}

// ---------------------------------------------------------------------- snapshot_test.go

struct TesterVote {
    validator: &'static str,
    voted: &'static str,
    auth: bool,
}

fn v(validator: &'static str) -> TesterVote {
    TesterVote { validator, voted: "", auth: false }
}

fn vote(validator: &'static str, voted: &'static str, auth: bool) -> TesterVote {
    TesterVote { validator, voted, auth }
}

/// Go `testerAccountPool`.
#[derive(Default)]
struct TesterAccountPool {
    accounts: Mutex<BTreeMap<String, PrivateKey>>,
}

impl TesterAccountPool {
    fn address(&self, account: &str) -> Address {
        let mut a = self.accounts.lock().unwrap();
        // Ensure we have a persistent key for the account
        let n = a.len() as u64;
        let k = a.entry(account.to_string()).or_insert_with(|| test_key(5000 + n));
        key_address(k)
    }

    fn key(&self, account: &str) -> PrivateKey {
        self.address(account);
        self.accounts.lock().unwrap()[account].clone()
    }

    fn write_validator_vote(&self, header: &mut Header, recipient: &str, authorize: bool) -> Result<(), quorum_consensus::Error> {
        apply_header_qbft_extra(header, vec![write_vote_fn(self.address(recipient), authorize)])
    }
}

struct VotingTest {
    epoch: u64,
    validators: Vec<&'static str>,
    votes: Vec<TesterVote>,
    results: Vec<&'static str>,
}

fn vt(epoch: u64, validators: &[&'static str], votes: Vec<TesterVote>, results: &[&'static str]) -> VotingTest {
    VotingTest { epoch, validators: validators.to_vec(), votes, results: results.to_vec() }
}

/// Tests that voting is evaluated correctly for various simple and complex scenarios.
#[test]
fn test_voting() {
    // Define the various voting scenarios to test
    let tests = vec![
        // Single validator, no votes cast
        vt(0, &["A"], vec![v("A")], &["A"]),
        // Single validator, voting to add two others (only accept first, second needs 2 votes)
        vt(0, &["A"], vec![vote("A", "B", true), v("B"), vote("A", "C", true)], &["A", "B"]),
        // Two validators, voting to add three others (only accept first two, third needs 3 votes already)
        vt(
            0,
            &["A", "B"],
            vec![vote("A", "C", true), vote("B", "C", true), vote("A", "D", true), vote("B", "D", true), v("C"), vote("A", "E", true), vote("B", "E", true)],
            &["A", "B", "C", "D"],
        ),
        // Single validator, dropping itself (weird, but one less cornercase by explicitly allowing this)
        vt(0, &["A"], vec![vote("A", "A", false)], &[]),
        // Two validators, actually needing mutual consent to drop either of them (not fulfilled)
        vt(0, &["A", "B"], vec![vote("A", "B", false)], &["A", "B"]),
        // Two validators, actually needing mutual consent to drop either of them (fulfilled)
        vt(0, &["A", "B"], vec![vote("A", "B", false), vote("B", "B", false)], &["A"]),
        // Three validators, two of them deciding to drop the third
        vt(0, &["A", "B", "C"], vec![vote("A", "C", false), vote("B", "C", false)], &["A", "B"]),
        // Four validators, consensus of two not being enough to drop anyone
        vt(0, &["A", "B", "C", "D"], vec![vote("A", "C", false), vote("B", "C", false)], &["A", "B", "C", "D"]),
        // Four validators, consensus of three already being enough to drop someone
        vt(0, &["A", "B", "C", "D"], vec![vote("A", "D", false), vote("B", "D", false), vote("C", "D", false)], &["A", "B", "C"]),
        // Authorizations are counted once per validator per target
        vt(0, &["A", "B"], vec![vote("A", "C", true), v("B"), vote("A", "C", true), v("B"), vote("A", "C", true)], &["A", "B"]),
        // Authorizing multiple accounts concurrently is permitted
        vt(
            0,
            &["A", "B"],
            vec![vote("A", "C", true), v("B"), vote("A", "D", true), v("B"), v("A"), vote("B", "D", true), v("A"), vote("B", "C", true)],
            &["A", "B", "C", "D"],
        ),
        // Deauthorizations are counted once per validator per target
        vt(0, &["A", "B"], vec![vote("A", "B", false), v("B"), vote("A", "B", false), v("B"), vote("A", "B", false)], &["A", "B"]),
        // Deauthorizing multiple accounts concurrently is permitted
        vt(
            0,
            &["A", "B", "C", "D"],
            vec![
                vote("A", "C", false),
                v("B"),
                v("C"),
                vote("A", "D", false),
                v("B"),
                v("C"),
                v("A"),
                vote("B", "D", false),
                vote("C", "D", false),
                v("A"),
                vote("B", "C", false),
            ],
            &["A", "B"],
        ),
        // Votes from deauthorized validators are discarded immediately (deauth votes)
        vt(0, &["A", "B", "C"], vec![vote("C", "B", false), vote("A", "C", false), vote("B", "C", false), vote("A", "B", false)], &["A", "B"]),
        // Votes from deauthorized validators are discarded immediately (auth votes)
        vt(0, &["A", "B", "C"], vec![vote("C", "B", false), vote("A", "C", false), vote("B", "C", false), vote("A", "B", false)], &["A", "B"]),
        // Cascading changes are not allowed, only the the account being voted on may change
        vt(
            0,
            &["A", "B", "C", "D"],
            vec![
                vote("A", "C", false),
                v("B"),
                v("C"),
                vote("A", "D", false),
                vote("B", "C", false),
                v("C"),
                v("A"),
                vote("B", "D", false),
                vote("C", "D", false),
            ],
            &["A", "B", "C"],
        ),
        // Changes reaching consensus out of bounds (via a deauth) execute on touch
        vt(
            0,
            &["A", "B", "C", "D"],
            vec![
                vote("A", "C", false),
                v("B"),
                v("C"),
                vote("A", "D", false),
                vote("B", "C", false),
                v("C"),
                v("A"),
                vote("B", "D", false),
                vote("C", "D", false),
                v("A"),
                vote("C", "C", true),
            ],
            &["A", "B"],
        ),
        // Changes reaching consensus out of bounds (via a deauth) may go out of consensus on first touch
        vt(
            0,
            &["A", "B", "C", "D"],
            vec![
                vote("A", "C", false),
                v("B"),
                v("C"),
                vote("A", "D", false),
                vote("B", "C", false),
                v("C"),
                v("A"),
                vote("B", "D", false),
                vote("C", "D", false),
                v("A"),
                vote("B", "C", true),
            ],
            &["A", "B", "C"],
        ),
        // Ensure that pending votes don't survive authorization status changes. This corner case can only appear if a validator is
        // quickly added, remove and then readded (or the inverse), while one of the original voters dropped. If a past vote is left
        // cached in the system somewhere, this will interfere with the final validator outcome.
        vt(
            0,
            &["A", "B", "C", "D", "E"],
            vec![
                vote("A", "F", true), // Authorize F, 3 votes needed
                vote("B", "F", true),
                vote("C", "F", true),
                vote("D", "F", false), // Deauthorize F, 4 votes needed (leave A's previous vote "unchanged")
                vote("E", "F", false),
                vote("B", "F", false),
                vote("C", "F", false),
                vote("D", "F", true), // Almost authorize F, 2/3 votes needed
                vote("E", "F", true),
                vote("B", "A", false), // Deauthorize A, 3 votes needed
                vote("C", "A", false),
                vote("D", "A", false),
                vote("B", "F", true), // Finish authorizing F, 3/3 votes needed
            ],
            &["B", "C", "D", "E", "F"],
        ),
        // Epoch transitions reset all votes to allow chain checkpointing
        vt(3, &["A", "B"], vec![vote("A", "C", true), v("B"), v("A"), vote("B", "C", true)], &["A", "B"]),
    ];

    // Run through the scenarios and test them
    for (i, tt) in tests.iter().enumerate() {
        // Create the account pool and generate the initial set of validators
        let accounts = TesterAccountPool::default();

        let mut validators: Vec<Address> = tt.validators.iter().map(|n| accounts.address(n)).collect();
        validators.sort_by(|a, b| a.0.cmp(&b.0));

        let genesis = genesis(&validators, true);
        let mut config = crate::config::Config::default();
        config.test_qbft_block = Some(U256::ZERO);
        if tt.epoch != 0 {
            config.epoch = tt.epoch;
        }
        let block_period = config.get_config(&U256::from(1u64)).block_period;

        let (chain, backend) = new_blockchain_from_config(&genesis, &[accounts.key(tt.validators[0])], config);

        // Assemble a chain of headers from the cast votes
        let mut headers: Vec<Header> = Vec::new();
        for (j, vt) in tt.votes.iter().enumerate() {
            let block_number = j as u64 + 1;
            let mut h = Header {
                number: U256::from(block_number),
                time: j as u64 * block_period,
                coinbase: accounts.address(vt.validator),
                difficulty: crate::common::default_difficulty(),
                mix_digest: ISTANBUL_DIGEST,
                ..Default::default()
            };
            let _ = apply_header_qbft_extra(&mut h, vec![write_validators(validators.clone())]);

            if j > 0 {
                h.parent_hash = headers[j - 1].hash();
            }

            let n = h.extra.len().min(genesis.extra_data.len());
            h.extra[..n].copy_from_slice(&genesis.extra_data[..n]);

            if !vt.voted.is_empty() {
                accounts
                    .write_validator_vote(&mut h, vt.voted, vt.auth)
                    .unwrap_or_else(|e| panic!("Error writeValidatorVote test: {j}, validator: {}, voteType: {} (err={e})", vt.voted, vt.auth));
            }
            headers.push(h);
        }

        // Pass all the headers through the engine and ensure tallying succeeds
        let head = headers.last().unwrap().clone();
        let parents: Vec<Arc<Header>> = headers.iter().cloned().map(Arc::new).collect();
        let snap = backend
            .snapshot(&*chain, head.number.as_limbs()[0], head.hash(), &parents)
            .unwrap_or_else(|e| panic!("test {i}: failed to create voting snapshot: {e}"));

        // Verify the final list of validators against the expected ones
        let mut want: Vec<Address> = tt.results.iter().map(|n| accounts.address(n)).collect();
        want.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(snap.validators(), want, "test {i}: validators mismatch");
        backend.stop().unwrap();
    }
}

#[test]
fn test_save_and_load() {
    let snap = Snapshot {
        epoch: 5,
        number: 10,
        hash: Hash::from_hex("1234567890"),
        votes: Some(vec![Vote { validator: string_to_address("1234567891"), block: 15, address: string_to_address("1234567892"), authorize: false }]),
        tally: [(string_to_address("1234567893"), Tally { authorize: false, votes: 20 })].into_iter().collect(),
        val_set: new_set(&[string_to_address("1234567894"), string_to_address("1234567895")], &ProposerPolicy::new_round_robin()),
    };
    let db = quorum_ethdb::rawdb::new_memory_database();
    snap.store(&*db).expect("store snapshot failed");

    let snap1 = Snapshot::load(snap.epoch, &*db, &snap.hash).expect("load snapshot failed");
    assert_eq!(snap.epoch, snap1.epoch, "epoch mismatch");
    assert_eq!(snap.hash, snap1.hash, "hash mismatch");
    assert_eq!(snap.to_json(), snap1.to_json(), "votes, tally and validator set mismatch");
    assert_eq!(snap.validators(), snap1.validators());
}
