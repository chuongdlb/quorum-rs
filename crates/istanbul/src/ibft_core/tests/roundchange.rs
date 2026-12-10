//! Port of `ibft/core/roundchange_test.go`.

use quorum_common::{Hash, U256};

use super::testbackend::*;
use crate::ibft_core::RoundChangeSet;
use crate::ibft_types::{encode, Message, MSG_ROUND_CHANGE};
use crate::types::Subject;
use crate::validator::{new_set, ProposerPolicy};

#[test]
fn test_round_change_set() {
    let vset = new_set(&generate_validators(4), &ProposerPolicy::new_round_robin());
    let mut rc = RoundChangeSet::new(vset.clone());

    let v = view(1, 1);
    let r = Subject { view: v.clone(), digest: Hash::ZERO };
    let m = encode(&r);
    let round = v.round.as_limbs()[0];

    // Test Add()
    // Add message from all validators
    for (i, val) in vset.list().iter().enumerate() {
        let msg = Message { code: MSG_ROUND_CHANGE, msg: m.clone(), address: val.address(), ..Default::default() };
        let _ = rc.add(&v.round, msg);
        assert_eq!(rc.round_changes[&round].size(), i + 1, "the size of round change messages mismatch");
    }

    // Add message again from all validators, but the size should be the same
    for val in vset.list() {
        let msg = Message { code: MSG_ROUND_CHANGE, msg: m.clone(), address: val.address(), ..Default::default() };
        let _ = rc.add(&v.round, msg);
        assert_eq!(rc.round_changes[&round].size(), vset.size(), "the size of round change messages mismatch");
    }

    // Test MaxRound()
    for i in 0..10i64 {
        let max_round = rc.max_round(i);
        if i <= vset.size() as i64 {
            assert!(max_round.is_some() && U256::from(max_round.unwrap() as u64) == v.round, "max round mismatch: have {max_round:?}, want {}", v.round);
        } else {
            assert_eq!(max_round, None, "max round mismatch: want nil");
        }
    }

    // Test Clear()
    for i in 0..2u64 {
        rc.clear(&U256::from(i));
        assert_eq!(rc.round_changes[&round].size(), vset.size(), "the size of round change messages mismatch");
    }
    rc.clear(&U256::from(2u64));
    assert!(!rc.round_changes.contains_key(&round), "the change messages mismatch: want nil");
}
