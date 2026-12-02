//! Port of `qbft/core/justification_test.go` (`TestJustifyTrue`, `TestJustifyFalse`).
//!
//! The Go tests only fail when `isJustified` accepts a case that must be rejected (the
//! `Justify True` direction is never asserted there); here both directions are asserted, with
//! the same case enumeration and a seeded random generator in place of the clock-seeded one.

use std::sync::Arc;

use quorum_common::{keccak256, Address, U256};
use quorum_types::{Block, Header};

use crate::qbft_core::is_justified;
use crate::qbft_types::{Prepare, RoundChange, SignedRoundChangePayload};
use crate::types::Proposal;
use crate::validator::{new_set, ProposerPolicy, SortBy};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E3779B97F4A7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
        z ^ (z >> 31)
    }
    /// Go `rng.Intn`.
    fn intn(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn generate_validators(n: usize, rng: &mut Rng) -> Vec<Address> {
    (0..n)
        .map(|_| {
            let k = quorum_crypto::to_ecdsa(&keccak256(&rng.next().to_be_bytes()).0).unwrap();
            quorum_crypto::pubkey_to_address(&k.public_key())
        })
        .collect()
}

/// Go `makeBlock` of the test: a header with only the number set.
fn make_block(number: u64) -> Proposal {
    Arc::new(Block::new_with_header(&Header { difficulty: U256::ZERO, number: U256::from(number), ..Default::default() }))
}

fn create_round_change_message(from: Address, prepared_round: i64, prepared_block: Option<&Proposal>) -> SignedRoundChangePayload {
    let mut m = RoundChange::new(U256::from(1u64), U256::from(1u64), Some(U256::from(prepared_round as u64)), prepared_block);
    m.set_source(from);
    m.signed
}

fn create_prepare_message(from: Address, round: u64, prepared_block: &Proposal) -> Prepare {
    Prepare::new_with_sig_and_source(U256::from(1u64), U256::from(round), prepared_block.hash(), Vec::new(), from)
}

#[allow(clippy::too_many_arguments)]
fn test_parameterized_case(
    rng: &mut Rng,
    quorum_size: usize,
    rc_for_nil: usize,
    rc_equal_to_target_round: usize,
    rc_lower_than_target_round: usize,
    rc_higher_than_target_round: usize,
    prepares_for_target_round: usize,
    prepares_not_for_target_round: usize,
    message_justified: bool,
) {
    let pp = ProposerPolicy::new_round_robin();
    pp.use_sort(SortBy::Byte);
    let validator_set = new_set(&generate_validators(quorum_size, rng), &pp);
    let block = make_block(1);
    let target_prepared_round: i64 = 5;

    assert!(
        rc_for_nil + rc_equal_to_target_round + rc_lower_than_target_round + rc_higher_than_target_round <= quorum_size,
        "round change counts exceed quorumSize"
    );
    assert!(prepares_for_target_round + prepares_not_for_target_round <= quorum_size, "prepare counts exceed quorumSize");

    // ROUND-CHANGE messages
    let mut round_change_messages = Vec::new();
    for (index, validator) in validator_set.list().iter().enumerate() {
        let from = validator.address();
        let m = if index < rc_for_nil {
            create_round_change_message(from, 0, None)
        } else if index < rc_for_nil + rc_equal_to_target_round {
            create_round_change_message(from, target_prepared_round, Some(&block))
        } else if index < rc_for_nil + rc_equal_to_target_round + rc_lower_than_target_round {
            create_round_change_message(from, rng.intn((target_prepared_round - 1) as u64) as i64 + 1, Some(&block))
        } else if index < rc_for_nil + rc_equal_to_target_round + rc_lower_than_target_round + rc_higher_than_target_round {
            create_round_change_message(from, (rng.intn(target_prepared_round as u64) as i64) + target_prepared_round + 1, Some(&block))
        } else {
            break;
        };
        round_change_messages.push(m);
    }

    // PREPARE messages
    let mut prepare_messages = Vec::new();
    for (index, validator) in validator_set.list().iter().enumerate() {
        let from = validator.address();
        let m = if index < prepares_for_target_round {
            create_prepare_message(from, target_prepared_round as u64, &block)
        } else if index < prepares_for_target_round + prepares_not_for_target_round {
            let mut other = target_prepared_round as u64;
            while other == target_prepared_round as u64 {
                other = rng.next() >> 1;
            }
            create_prepare_message(from, other, &block)
        } else {
            break;
        };
        prepare_messages.push(m);
    }

    let res = is_justified(&block, &round_change_messages, &prepare_messages, quorum_size as i64);
    assert_eq!(
        res.is_ok(),
        message_justified,
        "quorumSize = {quorum_size}, rcForNil = {rc_for_nil}, rcEqualToTargetRound = {rc_equal_to_target_round}, rcLowerThanTargetRound = {rc_lower_than_target_round}, rcHigherThanTargetRound = {rc_higher_than_target_round}, preparesForTargetRound = {prepares_for_target_round}, preparesNotForTargetRound = {prepares_not_for_target_round} (expected {message_justified}, got {res:?})"
    );
}

/// Tests combinations of justifications that evaluate to true.
#[test]
fn test_justify_true() {
    let mut rng = Rng(0x7157);
    let mut cases = 0;
    for quorum_size in 3..=10usize {
        // All ROUND-CHANGE messages have pr/pb nil
        test_parameterized_case(&mut rng, quorum_size, quorum_size, 0, 0, 0, 0, 0, true);
        cases += 1;

        // Some ROUND-CHANGE message has pr/pb not nil
        for equal in 1..=quorum_size {
            for less in 0..=quorum_size - equal {
                let nil = quorum_size - equal - less;
                test_parameterized_case(&mut rng, quorum_size, nil, equal, less, 0, quorum_size, 0, true);
                cases += 1;
            }
        }
    }
    assert!(cases > 100);
}

/// Tests combinations of justifications that evaluate to false.
#[test]
fn test_justify_false() {
    let mut rng = Rng(0xfa15e);
    let mut cases = 0;
    for quorum_size in 3..=10usize {
        // Total ROUND-CHANGE messages less than quorumSize, all have pr/pb nil
        for total_round_change in 0..quorum_size {
            test_parameterized_case(&mut rng, quorum_size, total_round_change, 0, 0, 0, 0, 0, false);
            cases += 1;
        }
        // some has pr/pb not nil
        for total_round_change in 0..quorum_size {
            for equal in 1..=total_round_change {
                for less in 0..=total_round_change - equal {
                    let nil = total_round_change - equal - less;
                    test_parameterized_case(&mut rng, quorum_size, nil, equal, less, 0, quorum_size, 0, false);
                    cases += 1;
                }
            }
        }

        // Total ROUND-CHANGE messages equal to quorumSize
        for equal in 1..=quorum_size {
            for less in 0..=quorum_size - equal {
                let nil = quorum_size - equal - less;

                // Total PREPARE messages less than quorumSize
                for total in 0..quorum_size {
                    test_parameterized_case(&mut rng, quorum_size, nil, equal, less, 0, total, quorum_size - total, false);
                    cases += 1;
                }

                // Total PREPARE messages equal to quorumSize and some PREPARE message has round different than others
                for different in 1..=quorum_size {
                    test_parameterized_case(&mut rng, quorum_size, nil, equal, less, 0, quorum_size - different, different, false);
                    cases += 1;
                }
            }
        }
    }
    assert!(cases > 1000);
}
