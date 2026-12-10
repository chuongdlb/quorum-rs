//! Port of `ibft/core/core_test.go`, plus checks of the round change timeout arithmetic and
//! the backlog priority (not tested in Go).

use std::time::Duration;

use quorum_common::{Address, Hash, U256};

use super::testbackend::*;
use crate::ibft_core::backlog::to_priority;
use crate::ibft_types::{encode, Message, MSG_COMMIT, MSG_PREPARE, MSG_PREPREPARE, MSG_ROUND_CHANGE};
use crate::types::{Preprepare, Subject};

#[test]
fn test_new_request() {
    let n = 4u64;
    let f = 1u64;

    let sys = new_test_system_with_backend(n, f);

    let closer = sys.run(true);

    let request1 = make_block(1);
    sys.backends[0].new_request(request1.clone());

    std::thread::sleep(Duration::from_secs(1));

    let request2 = make_block(2);
    sys.backends[0].new_request(request2.clone());

    std::thread::sleep(Duration::from_secs(1));

    for backend in &sys.backends {
        let committed = backend.committed_msgs.lock().unwrap();
        assert_eq!(committed.len(), 2, "the number of executed requests mismatch");
        assert_eq!(request1.number(), committed[0].commit_proposal.number(), "the number of requests mismatch");
        assert_eq!(request2.number(), committed[1].commit_proposal.number(), "the number of requests mismatch");
    }
    closer.close();
}

#[test]
fn test_quorum_size() {
    let n = 4u64;
    let f = 1u64;

    let sys = new_test_system_with_backend(n, f);
    let backend = &sys.backends[0];
    let c = backend.engine();

    let s = c.lock();
    let val_set = s.vs().clone();
    for i in 1..=1000 {
        val_set.add_validator(&Address::from_string(&i.to_string()));
        let q = c.quorum_size(&s);
        let size = val_set.size() as i64;
        assert!(
            !(2 * q <= size + val_set.f() || 2 * q > size + val_set.f() + 2),
            "quorumSize constraint failed, expected value (2*QuorumSize > Size+F && 2*QuorumSize <= Size+F+2) to be:true, got: false, for size: {size}"
        );
    }
}

#[test]
fn test_nil_committed_seal_with_empty_proposal() {
    let n = 4u64;
    let f = 1u64;

    let sys = new_test_system_with_backend(n, f);
    let backend = &sys.backends[0];
    let c = backend.engine();
    let mut s = c.lock();
    // Set the current round state with an empty proposal. Go sets a Preprepare whose Proposal
    // is nil, which a `Preprepare` cannot hold; without a Preprepare the round state's
    // Proposal() is nil just the same.
    s.cur_mut().preprepare = None;
    assert!(s.cur().proposal().is_none());

    // Create a Commit message
    let subject = Subject { view: s.current_view(), digest: Hash::from_string("1234567890") };
    let subject_payload = encode(&subject);
    let mut msg = Message { code: MSG_COMMIT, msg: subject_payload.clone(), ..Default::default() };

    let _ = c.finalize_message(&s, &mut msg);

    assert!(msg.committed_seal.is_empty(), "Unexpected committed seal: {:?}", msg.committed_seal);
    // The message was still finalized (sender and signature set).
    assert_eq!(msg.address, backend.address);
    assert_eq!(msg.signature, backend.address.0.to_vec());

    // Positive control (not in Go): with a proposal the COMMIT carries the committed seal (the
    // test backend signs with its address).
    let view = s.current_view();
    s.cur_mut().set_preprepare(Preprepare { view, proposal: new_test_proposal() });
    let mut msg = Message { code: MSG_COMMIT, msg: subject_payload, ..Default::default() };
    c.finalize_message(&s, &mut msg).unwrap();
    assert_eq!(msg.committed_seal, backend.address.0.to_vec());
}

#[test]
fn test_round_change_timeout() {
    let sys = new_test_system_with_backend(1, 0);
    let c = sys.backends[0].engine();
    let mut s = c.lock();
    // DefaultConfig.RequestTimeout = 10000 ms.
    assert_eq!(c.round_change_timeout(&s), Duration::from_millis(10_000));
    s.cur_mut().set_round(U256::from(1u64));
    assert_eq!(c.round_change_timeout(&s), Duration::from_millis(12_000));
    s.cur_mut().set_round(U256::from(5u64));
    assert_eq!(c.round_change_timeout(&s), Duration::from_millis(42_000));
    // float64(2^63) -> int64 is math.MinInt64 on amd64; MinInt64 * 1e9 wraps to 0 ns, leaving
    // the bare request timeout.
    s.cur_mut().set_round(U256::from(63u64));
    assert_eq!(c.round_change_timeout(&s), Duration::from_millis(10_000));
    s.cur_mut().set_round(U256::from(200u64));
    assert_eq!(c.round_change_timeout(&s), Duration::from_millis(10_000));
}

#[test]
fn test_to_priority() {
    let v = view(2, 5);
    // -(seq*1000 + round*10 + msgPriority)
    assert_eq!(to_priority(MSG_PREPREPARE, &v), -5021.0);
    assert_eq!(to_priority(MSG_COMMIT, &v), -5022.0);
    assert_eq!(to_priority(MSG_PREPARE, &v), -5023.0);
    // ROUND CHANGE: -(seq*1000)
    assert_eq!(to_priority(MSG_ROUND_CHANGE, &v), -5000.0);
    // uint64 wrap: 2^64-1 sequence times 1000.
    let big = crate::types::View { round: U256::ZERO, sequence: U256::from(u64::MAX) };
    assert_eq!(to_priority(MSG_ROUND_CHANGE, &big), -(u64::MAX.wrapping_mul(1000) as f32));
}
