//! Ports of `ibft/engine/engine_test.go` and `qbft/engine/engine_test.go`.

use std::sync::Arc;

use quorum_common::{Address, U256};
use quorum_types::{extract_istanbul_extra, Header, IstanbulExtra, QBFTExtra, ValidatorVote, ISTANBUL_EXTRA_SEAL, ISTANBUL_EXTRA_VANITY, QBFT_AUTH_VOTE};

use crate::backend::IstanbulEngine;
use crate::errors::{ERR_INVALID_COMMITTED_SEALS, ERR_INVALID_SIGNATURE};
use crate::{ibft_engine, qbft_engine};

fn addr(h: &str) -> Address {
    Address::from_slice(&hex::decode(h.trim_start_matches("0x")).unwrap())
}

fn validators() -> Vec<Address> {
    vec![
        addr("0x44add0ec310f115a0e603b2d7db9f067778eaf8a"),
        addr("0x294fc7e8f22b3bcdcf955dd7ff3ba2ed833f8212"),
        addr("0x6beaaed781d2d2ab6350f5c4566a2c6eaac407a6"),
        addr("0x8be76812f765c24641ec63dc2852b378aba2b440"),
    ]
}

fn seal65() -> Vec<u8> {
    let mut s = vec![1u8, 2, 3];
    s.resize(ISTANBUL_EXTRA_SEAL, 0);
    s
}

const IBFT_RAW: &str = "f858f8549444add0ec310f115a0e603b2d7db9f067778eaf8a94294fc7e8f22b3bcdcf955dd7ff3ba2ed833f8212946beaaed781d2d2ab6350f5c4566a2c6eaac407a6948be76812f765c24641ec63dc2852b378aba2b44080c0";

// ------------------------------------------------------------------------ ibft engine_test.go

#[test]
fn ibft_test_engine() {
    // TestEngine: the constructor returns an object implementing istanbul.Engine.
    let cfg = Arc::new(crate::config::Config::default());
    let sign: ibft_engine::SignerFn = Arc::new(|_| Ok(Vec::new()));
    let e = ibft_engine::Engine::new(cfg, Address::default(), sign);
    let _: &dyn IstanbulEngine = &e;
}

#[test]
fn ibft_test_prepare_extra() {
    let vanity = vec![0u8; ISTANBUL_EXTRA_VANITY];
    let mut expected = vanity.clone();
    expected.extend(hex::decode(IBFT_RAW).unwrap());

    let mut h = Header { extra: vanity.clone(), ..Default::default() };
    assert_eq!(ibft_engine::prepare_extra(&mut h, &validators()), expected);

    // append useless information to extra-data
    let mut e2 = vanity.clone();
    e2.extend(vec![0u8; 15]);
    h.extra = e2;
    assert_eq!(ibft_engine::prepare_extra(&mut h, &validators()), expected);
}

#[test]
fn ibft_test_write_seal() {
    let mut extra = vec![0u8; ISTANBUL_EXTRA_VANITY];
    extra.extend(hex::decode(IBFT_RAW).unwrap());
    let expected_seal = seal65();
    let expected = IstanbulExtra { validators: validators(), seal: expected_seal.clone(), committed_seal: vec![] };

    let mut h = Header { extra, ..Default::default() };
    ibft_engine::write_seal(&mut h, &expected_seal).unwrap();
    assert_eq!(extract_istanbul_extra(&h).unwrap(), expected);

    // invalid seal
    let mut bad = expected_seal.clone();
    bad.push(0);
    assert_eq!(ibft_engine::write_seal(&mut h, &bad).unwrap_err(), ERR_INVALID_SIGNATURE());
}

#[test]
fn ibft_test_write_committed_seals() {
    let mut extra = vec![0u8; ISTANBUL_EXTRA_VANITY];
    extra.extend(hex::decode(IBFT_RAW).unwrap());
    let seal = seal65();
    let expected = IstanbulExtra { validators: validators(), seal: vec![], committed_seal: vec![seal.clone()] };

    let mut h = Header { extra, ..Default::default() };
    ibft_engine::write_committed_seals(&mut h, &[seal.clone()]).unwrap();
    assert_eq!(extract_istanbul_extra(&h).unwrap(), expected);

    // invalid seal
    let mut bad = seal.clone();
    bad.push(0);
    assert_eq!(ibft_engine::write_committed_seals(&mut h, &[bad]).unwrap_err(), ERR_INVALID_COMMITTED_SEALS());
    // empty list
    assert_eq!(ibft_engine::write_committed_seals(&mut h, &[]).unwrap_err(), ERR_INVALID_COMMITTED_SEALS());
}

// ------------------------------------------------------------------------ qbft engine_test.go

fn qbft_extra_expect(round: u32, seals: Vec<Vec<u8>>, vanity: Vec<u8>) -> QBFTExtra {
    QBFTExtra { vanity_data: vanity, validators: validators(), vote: None, round, committed_seal: seals }
}

#[test]
fn qbft_test_prepare_extra() {
    let expected = hex::decode("f87aa00000000000000000000000000000000000000000000000000000000000000000f8549444add0ec310f115a0e603b2d7db9f067778eaf8a94294fc7e8f22b3bcdcf955dd7ff3ba2ed833f8212946beaaed781d2d2ab6350f5c4566a2c6eaac407a6948be76812f765c24641ec63dc2852b378aba2b440c080c0").unwrap();
    let mut h = Header::default();
    qbft_engine::apply_header_qbft_extra(&mut h, vec![qbft_engine::write_validators(validators())]).unwrap();
    assert_eq!(h.extra, expected);
}

#[test]
fn qbft_test_write_committed_seals() {
    let raw = hex::decode("f85a80f8549444add0ec310f115a0e603b2d7db9f067778eaf8a94294fc7e8f22b3bcdcf955dd7ff3ba2ed833f8212946beaaed781d2d2ab6350f5c4566a2c6eaac407a6948be76812f765c24641ec63dc2852b378aba2b440c080c0").unwrap();
    let seal = seal65();
    let mut h = Header { extra: raw, ..Default::default() };
    let e = engine_for_tests_qbft();
    e.commit_header(&mut h, &[seal.clone()], &U256::ZERO).unwrap();
    let got = quorum_types::extract_qbft_extra(&h).unwrap();
    assert_eq!(got, qbft_extra_expect(0, vec![seal.clone()], vec![]));

    // invalid seal
    let mut bad = seal.clone();
    bad.push(0);
    assert_eq!(e.commit_header(&mut h, &[bad], &U256::ZERO).unwrap_err(), ERR_INVALID_COMMITTED_SEALS());
}

fn engine_for_tests_qbft() -> qbft_engine::Engine {
    let cfg = Arc::new(crate::config::Config::default());
    let sign: ibft_engine::SignerFn = Arc::new(|_| Ok(Vec::new()));
    qbft_engine::Engine::new(cfg, Address::default(), sign)
}

#[test]
fn qbft_test_write_round_number() {
    let raw = hex::decode("f85a80f8549444add0ec310f115a0e603b2d7db9f067778eaf8a94294fc7e8f22b3bcdcf955dd7ff3ba2ed833f8212946beaaed781d2d2ab6350f5c4566a2c6eaac407a6948be76812f765c24641ec63dc2852b378aba2b440c005c0").unwrap();
    let mut h = Header { extra: raw, ..Default::default() };
    qbft_engine::apply_header_qbft_extra(
        &mut h,
        vec![qbft_engine::write_round_number(&U256::from(5u64))],
    )
    .unwrap();
    let got = quorum_types::extract_qbft_extra(&h).unwrap();
    assert_eq!(got, qbft_extra_expect(5, vec![], vec![]));
}

#[test]
fn qbft_test_write_validator_vote() {
    let raw = hex::decode("f85a80f8549444add0ec310f115a0e603b2d7db9f067778eaf8a94294fc7e8f22b3bcdcf955dd7ff3ba2ed833f8212946beaaed781d2d2ab6350f5c4566a2c6eaac407a6948be76812f765c24641ec63dc2852b378aba2b440c005c0").unwrap();
    let mut h = Header { extra: raw, ..Default::default() };
    let cand = addr("0x44add0ec310f115a0e603b2d7db9f06777123456");
    let e = engine_for_tests_qbft();
    e.write_vote(&mut h, &cand, true).unwrap();
    let got = quorum_types::extract_qbft_extra(&h).unwrap();
    assert_eq!(got.vote, Some(ValidatorVote { recipient_address: cand, vote_type: QBFT_AUTH_VOTE }));
    // and it reads back
    assert_eq!(e.read_vote(&h).unwrap(), (cand, true));
}
