//! Ports of the Go tests of `consensus/istanbul` (types_test.go, config_test.go),
//! `validator/default_test.go` and `ibft/types/message_test.go`.

use std::cmp::Ordering;
use std::sync::Arc;

use quorum_common::{Address, Hash, U256};
use quorum_params::{Transition, QBFT};
use quorum_types::{Block, Header};

use crate::config::Config;
use crate::errors::ERR_UNAUTHORIZED_ADDRESS;
use crate::ibft_types::{Message, MSG_PREPREPARE};
use crate::types::{Preprepare, Subject, View};
use crate::validator::{extract_validators, new_set, DefaultSet, ProposerPolicy};

fn u(n: u64) -> U256 {
    U256::from(n)
}

fn string_to_address(s: &str) -> Address {
    Address::from_slice(s.as_bytes())
}

// ------------------------------------------------------------------------- types_test.go

#[test]
fn test_view_compare() {
    let view = |s, r| View { sequence: u(s), round: u(r) };
    let src = view(2, 1);
    assert_eq!(src.cmp(&view(2, 1)), Ordering::Equal);
    assert_eq!(src.cmp(&view(1, 1)), Ordering::Greater); // larger Sequence
    assert_eq!(src.cmp(&view(2, 0)), Ordering::Greater); // larger Round
    assert_eq!(src.cmp(&view(3, 1)), Ordering::Less); // smaller Sequence
    assert_eq!(src.cmp(&view(2, 2)), Ordering::Less); // smaller Round
}

// ------------------------------------------------------------------------ config_test.go

#[test]
fn test_qbft_transition_at_block_zero() {
    let mut config = Config::default();
    config.test_qbft_block = None;
    config.transitions = vec![Transition { block: Some(u(0)), algorithm: QBFT.to_string(), ..Default::default() }];
    assert!(config.is_qbft_consensus_at(Some(&u(0))));
    assert!(config.is_qbft_consensus_at(None));
}

#[test]
fn test_proposer_policy_toml() {
    assert_eq!(crate::config::proposer_policy_id_from_toml("id = 2\n").unwrap(), 2);
    assert_eq!(crate::config::proposer_policy_to_toml(1), "id = 1\n");
}

/// The fields of Go's `reflect.DeepEqual(config, config)` that `GetConfig` can change.
fn fields(c: &Config) -> (u64, u64, u64, u64, Option<String>, Option<U256>, u64) {
    (c.request_timeout, c.block_period, c.empty_block_period, c.epoch, c.beneficiary_mode.clone(), c.block_reward, c.max_request_timeout_seconds)
}

#[test]
fn test_get_config() {
    let default = Config::default();
    assert_eq!(fields(&default.get_config_opt(None)), fields(&default));

    let mut config = Config::default();
    config.transitions = vec![
        Transition { block: Some(u(1)), epoch_length: 40000, ..Default::default() },
        Transition { block: Some(u(3)), block_period_seconds: 5, ..Default::default() },
        Transition { block: Some(u(5)), request_timeout_seconds: 15000, empty_block_period_seconds: None, ..Default::default() },
    ];
    let mut config1 = Config::default();
    config1.epoch = 40000;
    config1.block_period = 1; // default value
    config1.empty_block_period = 10; // default value
    let mut config3 = config1.clone();
    config3.block_period = 5;
    config3.empty_block_period = 10;
    let mut config5 = config3.clone();
    config5.empty_block_period = 5;
    config5.request_timeout = 15000;
    // Go applies the transitions to the *expected* config (c.GetConfig on a config that has the
    // transitions of the test's own copy); this test, like the Go one, calls GetConfig on the
    // expected configs which carry no transitions, so they must come back unchanged ...
    for (n, expected) in [(1, &config1), (2, &config1), (3, &config3), (4, &config3), (5, &config5), (10, &config5), (100, &config5)] {
        assert_eq!(fields(&expected.get_config(&u(n))), fields(expected), "block {n}");
    }
    // ... and the transitions themselves produce the values the Go table documents for the
    // fields they set.
    let c1 = config.get_config(&u(1));
    assert_eq!(c1.epoch, 40000);
    let c3 = config.get_config(&u(3));
    assert_eq!((c3.epoch, c3.block_period), (40000, 5));
    let c5 = config.get_config(&u(5));
    assert_eq!((c5.epoch, c5.block_period, c5.request_timeout), (40000, 5, 15_000_000));
    assert_eq!(config.get_config(&u(0)).epoch, 30000);
}

#[test]
fn test_is_qbft_consensus_at() {
    let default = Config::default();
    let mut config1 = Config::default();
    config1.test_qbft_block = None;
    let mut config2 = Config::default();
    config2.test_qbft_block = Some(u(5));
    let mut config3 = Config::default();
    config3.test_qbft_block = None;
    config3.transitions = vec![Transition { block: Some(u(10)), algorithm: QBFT.to_string(), ..Default::default() }];
    let tests: [(&Config, u64, bool); 11] = [
        (&default, 0, true),
        (&default, 10, true),
        (&config1, 0, false),
        (&config1, 10, false),
        (&config2, 4, false),
        (&config2, 5, true),
        (&config2, 7, true),
        (&config3, 0, false),
        (&config3, 7, false),
        (&config3, 10, true),
        (&config3, 11, true),
    ];
    for (c, n, want) in tests {
        assert_eq!(c.is_qbft_consensus_at(Some(&u(n))), want, "block {n}");
    }
}

#[test]
fn test_get_validator_contract_address() {
    let (address, a1, a2, a3) = (Address::default(), Address([2; 20]), Address([4; 20]), Address([6; 20]));
    let mut config = Config::default();
    // Go's literals are `common.Address{0x2}`: the first byte is set
    let mk = |b: u64, a: Address| Transition { block: Some(u(b)), validator_contract_address: a, ..Default::default() };
    let first = |x: u8| {
        let mut a = Address::default();
        a.0[0] = x;
        a
    };
    let (a1, a2, a3) = (first(a1.0[0]), first(a2.0[0]), first(a3.0[0]));
    config.transitions = vec![mk(2, a1), mk(4, a2), mk(6, a3)];
    for (n, want) in [(0, address), (1, address), (2, a1), (3, a1), (4, a2), (5, a2), (10, a3), (100, a3)] {
        assert_eq!(config.get_validator_contract_address(&u(n)), want, "block {n}");
    }
}

// ------------------------------------------------------------------ validator/default_test.go

const TEST_ADDRESS: &str = "70524d664ffe731100208a0154e556f9bb679ae6";
const TEST_ADDRESS2: &str = "b37866a925bccd69cfa98d43b510f1d23d78a851";

#[test]
fn test_new_validator_set() {
    // 100 validators with random addresses
    let mut b = Vec::new();
    for _ in 0..100 {
        let key = quorum_crypto::generate_key();
        b.extend_from_slice(&quorum_crypto::pubkey_to_address(&key.public_key()).0);
    }
    let val_set = new_set(&extract_validators(&b), &ProposerPolicy::new_round_robin());
    // should be in ascending order of the checksummed strings
    for i in 0..99u64 {
        let val = val_set.get_by_index(i).unwrap();
        let next = val_set.get_by_index(i + 1).unwrap();
        assert!(val.to_string() < next.to_string(), "validator set is not sorted in ascending order");
    }
}

#[test]
fn test_normal_val_set() {
    let addr1 = Address::from_hex_lossy(TEST_ADDRESS);
    let addr2 = Address::from_hex_lossy(TEST_ADDRESS2);
    let val_set = DefaultSet::new(&[addr1, addr2], &ProposerPolicy::new_round_robin());
    assert_eq!(val_set.size(), 2);
    assert_eq!(val_set.get_by_index(0).unwrap().address(), addr1);
    assert!(val_set.get_by_index(2).is_none());
    assert_eq!(val_set.get_by_address(&addr2).1.unwrap().address(), addr2);
    let invalid = Address::from_hex_lossy("0x9535b2e7faaba5288511d89341d94a38063a349b");
    assert!(val_set.get_by_address(&invalid).1.is_none());
    // proposer
    assert_eq!(val_set.get_proposer().unwrap().address(), addr1);
    let last_proposer = addr1;
    val_set.calc_proposer(&last_proposer, 0);
    assert_eq!(val_set.get_proposer().unwrap().address(), addr2);
    val_set.calc_proposer(&last_proposer, 3);
    assert_eq!(val_set.get_proposer().unwrap().address(), addr1);
    // empty last proposer
    val_set.calc_proposer(&Address::default(), 3);
    assert_eq!(val_set.get_proposer().unwrap().address(), addr2);
}

#[test]
fn test_empty_val_set() {
    let val_set = new_set(&extract_validators(&[]), &ProposerPolicy::new_round_robin());
    assert_eq!(val_set.size(), 0);
    assert!(val_set.get_proposer().is_none());
    // Go: nil proposer == nil lookup result under reflect.DeepEqual
    assert!(val_set.is_proposer(&Address::from_hex_lossy("0x1")));
}

#[test]
fn test_add_and_remove_validator() {
    let val_set = new_set(&extract_validators(&[]), &ProposerPolicy::new_round_robin());
    assert!(val_set.add_validator(&string_to_address("2")), "the validator should be added");
    assert!(!val_set.add_validator(&string_to_address("2")), "the existing validator should not be added");
    val_set.add_validator(&string_to_address("1"));
    val_set.add_validator(&string_to_address("0"));
    assert_eq!(val_set.list().len(), 3);
    for (i, v) in val_set.list().iter().enumerate() {
        assert_eq!(v.address(), string_to_address(&i.to_string()), "the order of validators is wrong");
    }
    assert!(val_set.remove_validator(&string_to_address("2")));
    assert!(!val_set.remove_validator(&string_to_address("2")));
    assert_eq!(val_set.list().len(), 2);
    val_set.remove_validator(&string_to_address("1"));
    assert_eq!(val_set.list().len(), 1);
    val_set.remove_validator(&string_to_address("0"));
    assert_eq!(val_set.list().len(), 0);
}

#[test]
fn test_sticky_proposer() {
    let addr1 = Address::from_hex_lossy(TEST_ADDRESS);
    let addr2 = Address::from_hex_lossy(TEST_ADDRESS2);
    let val_set = DefaultSet::new(&[addr1, addr2], &ProposerPolicy::new_sticky());
    assert_eq!(val_set.get_proposer().unwrap().address(), addr1);
    val_set.calc_proposer(&addr1, 0);
    assert_eq!(val_set.get_proposer().unwrap().address(), addr1);
    val_set.calc_proposer(&addr1, 1);
    assert_eq!(val_set.get_proposer().unwrap().address(), addr2);
    val_set.calc_proposer(&Address::default(), 3);
    assert_eq!(val_set.get_proposer().unwrap().address(), addr2);
}

/// Beyond the Go test: the policy registry and re-sorting by `Use`, `Copy`, `F`.
#[test]
fn test_policy_use_copy_and_f() {
    let policy = ProposerPolicy::new_round_robin();
    let addrs: Vec<Address> = (1u8..=7).map(|i| Address([i.wrapping_mul(37); 20])).collect();
    let set = new_set(&addrs, &policy);
    assert_eq!(set.f(), 2); // ceil(7/3) - 1
    let (s3, s4) = (new_set(&addrs[..3], &policy), new_set(&addrs[..4], &policy));
    assert_eq!((s3.f(), s4.f()), (0, 1));
    assert_eq!(policy.registry_len(), 3);
    let cp = set.copy();
    assert_eq!(cp.list(), set.list());
    assert_eq!(policy.registry_len(), 4);
    policy.use_sort(crate::validator::SortBy::Byte);
    let bytes_sorted = crate::validator::sorted_addresses(&set.list());
    assert_eq!(set.list().iter().map(|v| v.address()).collect::<Vec<_>>(), bytes_sorted);
    policy.clear_registry();
    assert_eq!(policy.registry_len(), 0);
}

// -------------------------------------------------------------- ibft/types/message_test.go

fn make_block(number: u64) -> Block {
    let header = Header { difficulty: u(0), number: u(number), ..Default::default() };
    Block::new_with_header(&header)
}

#[test]
fn test_message_encode_decode() {
    // testPreprepare
    let pp = Preprepare { view: View { round: u(1), sequence: u(2) }, proposal: Arc::new(make_block(1)) };
    let m = Message { code: MSG_PREPREPARE, msg: crate::ibft_types::encode(&pp), address: Address::from_hex_lossy("0x1234567890"), ..Default::default() };
    let decoded = Message::from_payload(&m.payload(), None).unwrap();
    let dpp: Preprepare = decoded.decode().unwrap();
    assert_eq!(pp.proposal.hash(), dpp.proposal.hash());
    assert_eq!(pp.view, dpp.view);
    assert_eq!(pp.proposal.number(), dpp.proposal.number());

    // testSubject
    let s = Subject { view: View { round: u(1), sequence: u(2) }, digest: Hash::from_slice(b"1234567890") };
    let m = Message { code: MSG_PREPREPARE, msg: crate::ibft_types::encode(&s), address: Address::from_hex_lossy("0x1234567890"), ..Default::default() };
    let decoded = Message::from_payload(&m.payload(), None).unwrap();
    assert_eq!(decoded.decode::<Subject>().unwrap(), s);

    // testSubjectWithSignature
    let address = Address::from_hex_lossy("0x1234567890");
    let m = Message {
        code: MSG_PREPREPARE,
        msg: crate::ibft_types::encode(&s),
        address,
        signature: vec![0x01],
        committed_seal: Vec::new(),
    };
    let payload = m.payload();
    let ok = |_: &[u8], _: &[u8]| Ok(address);
    assert_eq!(Message::from_payload(&payload, Some(&ok)).unwrap(), m);
    assert_eq!(Message::from_payload(&payload, None).unwrap(), m);
    let unauthorized = |_: &[u8], _: &[u8]| Err(ERR_UNAUTHORIZED_ADDRESS());
    let err = Message::from_payload(&payload, Some(&unauthorized)).unwrap_err();
    assert!(err == ERR_UNAUTHORIZED_ADDRESS(), "error mismatch: have {err}");
    // a signer that is not the sender
    let wrong = |_: &[u8], _: &[u8]| Ok(Address([9; 20]));
    assert!(Message::from_payload(&payload, Some(&wrong)).unwrap_err() == crate::errors::ERR_INVALID_SIGNER());
}
