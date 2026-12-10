//! Port of `ibft/core/commit_test.go`.

use quorum_common::{Address, Hash, U256};
use quorum_consensus::Error;

use super::testbackend::*;
use crate::errors::{ERR_FAILED_DECODE_COMMIT, ERR_FUTURE_MESSAGE, ERR_INCONSISTENT_SUBJECT, ERR_OLD_MESSAGE};
use crate::ibft_core::commit::encode_subject;
use crate::ibft_core::RoundState;
use crate::ibft_types::{Message, MSG_COMMIT, STATE_COMMITTED, STATE_PREPARED, STATE_PREPREPARED};
use crate::types::{Subject, View};
use crate::validator::{new_set, ProposerPolicy, Validator};

#[test]
fn test_handle_commit() {
    let n = 4u64;
    let f = 1u64;

    let proposal = new_test_proposal();
    let expected_subject = Subject { view: View { round: U256::ZERO, sequence: proposal.number() }, digest: proposal.hash() };

    let test_cases: Vec<(TestSystem, Option<Error>)> = vec![
        (
            // normal case
            {
                let sys = new_test_system_with_backend(n, f);
                for (i, backend) in sys.backends.iter().enumerate() {
                    let c = backend.engine();
                    let mut s = c.lock();
                    s.val_set = backend.peers.clone();
                    s.current = Some(new_test_round_state(&view(0, 1), s.vs()));
                    if i == 0 {
                        // replica 0 is the proposer
                        s.state = STATE_PREPARED;
                    }
                }
                sys
            },
            None,
        ),
        (
            // future message
            {
                let sys = new_test_system_with_backend(n, f);
                for (i, backend) in sys.backends.iter().enumerate() {
                    let c = backend.engine();
                    let mut s = c.lock();
                    s.val_set = backend.peers.clone();
                    if i == 0 {
                        // replica 0 is the proposer
                        s.current = Some(new_test_round_state(&expected_subject.view, s.vs()));
                        s.state = STATE_PREPREPARED;
                    } else {
                        s.current = Some(new_test_round_state(&view(2, 3), s.vs()));
                    }
                }
                sys
            },
            Some(ERR_FUTURE_MESSAGE()),
        ),
        (
            // subject not match
            {
                let sys = new_test_system_with_backend(n, f);
                for (i, backend) in sys.backends.iter().enumerate() {
                    let c = backend.engine();
                    let mut s = c.lock();
                    s.val_set = backend.peers.clone();
                    if i == 0 {
                        // replica 0 is the proposer
                        s.current = Some(new_test_round_state(&expected_subject.view, s.vs()));
                        s.state = STATE_PREPREPARED;
                    } else {
                        s.current = Some(new_test_round_state(&view(0, 0), s.vs()));
                    }
                }
                sys
            },
            Some(ERR_OLD_MESSAGE()),
        ),
        (
            // jump state
            {
                let sys = new_test_system_with_backend(n, f);
                for (i, backend) in sys.backends.iter().enumerate() {
                    let c = backend.engine();
                    let mut s = c.lock();
                    s.val_set = backend.peers.clone();
                    s.current = Some(new_test_round_state(&View { round: U256::ZERO, sequence: proposal.number() }, s.vs()));
                    // only replica0 stays at StatePreprepared
                    // other replicas are at StatePrepared
                    if i != 0 {
                        s.state = STATE_PREPARED;
                    } else {
                        s.state = STATE_PREPREPARED;
                    }
                }
                sys
            },
            None,
        ),
        // TODO (Go): double send message
    ];

    let mut checked_committed = 0;
    'outer: for (system, expected_err) in test_cases {
        let _closer = system.run(false);

        let v0 = &system.backends[0];
        let r0 = v0.engine();

        for (i, v) in system.backends.iter().enumerate() {
            let validator = r0.lock().vs().get_by_index(i as u64).unwrap();
            let m = encode_subject(v.engine().lock().cur().subject().as_ref());
            let mut s = r0.lock();
            let res = r0.handle_commit(
                &mut s,
                &Message {
                    code: MSG_COMMIT,
                    msg: m,
                    address: validator.address(),
                    signature: Vec::new(),
                    committed_seal: validator.address().0.to_vec(), // small hack
                },
                &validator,
            );
            if let Err(err) = res {
                assert_eq!(Some(err), expected_err, "error mismatch");
                assert!(!s.cur().is_hash_locked(), "block should not be locked");
                continue 'outer;
            }
        }
        assert!(expected_err.is_none(), "expected error {expected_err:?} did not occur");

        let s = r0.lock();
        // prepared is normal case
        if s.state != STATE_COMMITTED {
            // There are not enough commit messages in core
            assert_eq!(s.state, STATE_PREPARED, "state mismatch");
            assert!((s.cur().commits.size() as i64) < r0.quorum_size(&s), "the size of commit messages should be less than {}", r0.quorum_size(&s));
            assert!(!s.cur().is_hash_locked(), "block should not be locked");
            continue;
        }

        // core should have 2F+1 before Ceil2Nby3Block or Ceil(2N/3) prepare messages
        assert!(
            s.cur().commits.size() as i64 >= r0.quorum_size(&s),
            "the size of commit messages should be larger than 2F+1 or Ceil(2N/3): size {}",
            r0.quorum_size(&s)
        );

        // check signatures large than F
        let committed = v0.committed_msgs.lock().unwrap();
        let committed_seals = &committed[0].committed_seals;
        let mut signed_count = 0;
        for validator in s.vs().list() {
            for seal in committed_seals {
                if validator.address().0[..] == seal[..Address::LEN] {
                    signed_count += 1;
                    break;
                }
            }
        }
        assert!(signed_count > s.vs().f(), "the expected signed count should be larger than {}, but got {}", s.vs().f(), signed_count);
        assert!(s.cur().is_hash_locked(), "block should be locked");
        checked_committed += 1;
    }
    // The normal and the jump-state cases both reach StateCommitted.
    assert_eq!(checked_committed, 2);
}

/// round is not checked for now
#[test]
fn test_verify_commit() {
    // for log purpose
    let peer = Validator::new(quorum_crypto::pubkey_to_address(&quorum_crypto::generate_key().public_key()));
    let val_set = new_set(&[peer.address()], &ProposerPolicy::new_round_robin());

    let sys = new_test_system_with_backend(1, 0);

    let cases: Vec<(Option<Error>, Subject, RoundState)> = vec![
        (
            // normal case
            None,
            Subject { view: view(0, 0), digest: new_test_proposal().hash() },
            new_test_round_state(&view(0, 0), &val_set),
        ),
        (
            // old message
            Some(ERR_INCONSISTENT_SUBJECT()),
            Subject { view: view(0, 0), digest: new_test_proposal().hash() },
            new_test_round_state(&view(1, 1), &val_set),
        ),
        (
            // different digest
            Some(ERR_INCONSISTENT_SUBJECT()),
            Subject { view: view(0, 0), digest: Hash::from_string("1234567890") },
            new_test_round_state(&view(1, 1), &val_set),
        ),
        (
            // malicious package(lack of sequence): Go sets Sequence to nil, which a `View`
            // cannot hold; the closest value (0) against the same round state.
            Some(ERR_INCONSISTENT_SUBJECT()),
            Subject { view: view(0, 0), digest: new_test_proposal().hash() },
            new_test_round_state(&view(1, 1), &val_set),
        ),
        (
            // wrong prepare message with same sequence but different round
            Some(ERR_INCONSISTENT_SUBJECT()),
            Subject { view: view(1, 0), digest: new_test_proposal().hash() },
            new_test_round_state(&view(0, 0), &val_set),
        ),
        (
            // wrong prepare message with same round but different sequence
            Some(ERR_INCONSISTENT_SUBJECT()),
            Subject { view: view(0, 1), digest: new_test_proposal().hash() },
            new_test_round_state(&view(0, 0), &val_set),
        ),
    ];
    let c = sys.backends[0].engine();
    for (i, (expected, commit, round_state)) in cases.into_iter().enumerate() {
        let mut s = c.lock();
        s.current = Some(round_state);
        // Go only compares when an error is returned; the exact result is checked here.
        assert_eq!(c.verify_commit(&s, &commit, &peer).err(), expected, "result {i}: error mismatch");
    }

    // The nil-sequence case on the wire: a COMMIT whose view lacks the sequence does not
    // decode (the Go decoder would yield a nil Sequence only through a hand-built struct).
    let mut s = c.lock();
    s.current = Some(new_test_round_state(&view(1, 1), &val_set));
    let mut payload = Vec::new();
    quorum_rlp::encode_list(&mut payload, |o| {
        quorum_rlp::encode_list(o, |o| quorum_rlp::Encodable::rlp_append(&U256::ZERO, o));
        quorum_rlp::Encodable::rlp_append(&new_test_proposal().hash(), o);
    });
    let msg = Message { code: MSG_COMMIT, msg: payload, address: peer.address(), ..Default::default() };
    assert_eq!(c.handle_commit(&mut s, &msg, &peer), Err(ERR_FAILED_DECODE_COMMIT()));
}
