//! Port of `ibft/core/message_set_test.go`.

use quorum_common::Hash;

use super::testbackend::*;
use crate::errors::ERR_UNAUTHORIZED_ADDRESS;
use crate::ibft_core::MessageSet;
use crate::ibft_types::{Message, MSG_PREPARE, MSG_PREPREPARE};
use crate::types::{Preprepare, Subject};

#[test]
fn test_message_set_with_preprepare() {
    let val_set = new_test_validator_set(4);

    let mut ms = MessageSet::new(val_set.clone());

    let v = view(0, 0);
    let pp = Preprepare { view: v, proposal: make_block(1) };

    let raw_pp = quorum_rlp::encode(&pp);
    let msg = Message { code: MSG_PREPREPARE, msg: raw_pp, address: val_set.get_proposer().unwrap().address(), ..Default::default() };

    assert_eq!(ms.add(msg.clone()), Ok(()));
    assert_eq!(ms.add(msg), Ok(()));
    assert_eq!(ms.size(), 1, "the size of message set mismatch");
}

#[test]
fn test_message_set_with_subject() {
    let val_set = new_test_validator_set(4);

    let mut ms = MessageSet::new(val_set.clone());

    let v = view(0, 0);
    let sub = Subject { view: v, digest: Hash::from_string("1234567890") };

    let raw_sub = quorum_rlp::encode(&sub);

    let msg = Message { code: MSG_PREPARE, msg: raw_sub, address: val_set.get_proposer().unwrap().address(), ..Default::default() };

    assert_eq!(ms.add(msg.clone()), Ok(()));
    assert_eq!(ms.add(msg), Ok(()));
    assert_eq!(ms.size(), 1, "the size of message set mismatch");

    // A message from a non-validator is rejected (messageSet.verify).
    let outsider = Message { address: generate_validators(1)[0], ..ms.values()[0].clone() };
    assert_eq!(ms.add(outsider), Err(ERR_UNAUTHORIZED_ADDRESS()));
    assert_eq!(ms.size(), 1);
}
