//! Port of `ibft/core/prepare_test.go`.

use quorum_common::{Hash, U256};
use quorum_consensus::Error;

use super::testbackend::*;
use crate::errors::{ERR_FUTURE_MESSAGE, ERR_INCONSISTENT_SUBJECT, ERR_OLD_MESSAGE};
use crate::ibft_core::commit::encode_subject;
use crate::ibft_core::RoundState;
use crate::ibft_types::{Message, MSG_COMMIT, MSG_PREPARE, STATE_PREPARED, STATE_PREPREPARED};
use crate::types::{Subject, View};
use crate::validator::{new_set, ProposerPolicy, Validator};

#[test]
fn test_handle_prepare() {
    let n = 4u64;
    let f = 1u64;

    let proposal = new_test_proposal();
    let expected_subject = Subject { view: View { round: U256::ZERO, sequence: proposal.number() }, digest: proposal.hash() };

    // Sets each backend's round state: replica 0 gets `first` and StatePreprepared, the others
    // `others` (None: the same as replica 0).
    let setup = |sys: &TestSystem, first: &View, others: Option<&View>| {
        for (i, backend) in sys.backends.iter().enumerate() {
            let c = backend.engine();
            let mut s = c.lock();
            s.val_set = backend.peers.clone();
            if i == 0 {
                // replica 0 is the proposer
                s.current = Some(new_test_round_state(first, s.vs()));
                s.state = STATE_PREPREPARED;
            } else {
                s.current = Some(new_test_round_state(others.unwrap_or(first), s.vs()));
            }
        }
    };

    let test_cases: Vec<(TestSystem, Option<Error>)> = vec![
        (
            // normal case
            {
                let sys = new_test_system_with_backend(n, f);
                setup(&sys, &view(0, 1), None);
                sys
            },
            None,
        ),
        (
            // future message
            {
                let sys = new_test_system_with_backend(n, f);
                setup(&sys, &expected_subject.view, Some(&view(2, 3)));
                sys
            },
            Some(ERR_FUTURE_MESSAGE()),
        ),
        (
            // subject not match
            {
                let sys = new_test_system_with_backend(n, f);
                setup(&sys, &expected_subject.view, Some(&view(0, 0)));
                sys
            },
            Some(ERR_OLD_MESSAGE()),
        ),
        (
            // subject not match
            {
                let sys = new_test_system_with_backend(n, f);
                setup(&sys, &expected_subject.view, Some(&view(0, 1)));
                sys
            },
            // Go expects ErrInconsistentSubject, but every replica's subject equals replica 0's
            // here (same view, same test proposal), so no error occurs and the case ends in
            // StatePrepared like the normal case; Go's loop only compares errors that occur.
            Some(ERR_INCONSISTENT_SUBJECT()),
        ),
        (
            {
                let mut sys = new_test_system_with_backend(n, f);

                // save less than Ceil(2*N/3) replica
                let keep = (2.0 * n as f64 / 3.0).ceil() as usize;
                sys.backends.drain(..keep);
                setup(&sys, &expected_subject.view, None);
                sys
            },
            None,
        ),
        // TODO (Go): double send message
    ];

    let mut outcomes = Vec::new();
    'outer: for (case, (system, expected_err)) in test_cases.into_iter().enumerate() {
        let _closer = system.run(false);

        let v0 = &system.backends[0];
        let r0 = v0.engine();

        for (i, v) in system.backends.iter().enumerate() {
            let validator = r0.lock().vs().get_by_index(i as u64).unwrap();
            let m = encode_subject(v.engine().lock().cur().subject().as_ref());
            let mut s = r0.lock();
            let res =
                r0.handle_prepare(&mut s, &Message { code: MSG_PREPARE, msg: m, address: validator.address(), ..Default::default() }, &validator);
            if let Err(err) = res {
                assert_eq!(Some(err), expected_err, "case {case}: error mismatch");
                assert!(!s.cur().is_hash_locked(), "case {case}: block should not be locked");
                outcomes.push("error");
                continue 'outer;
            }
        }

        let s = r0.lock();
        // prepared is normal case
        if s.state != STATE_PREPARED {
            // There are not enough PREPARE messages in core
            assert_eq!(s.state, STATE_PREPREPARED, "case {case}: state mismatch");
            assert!((s.cur().prepares.size() as i64) < r0.quorum_size(&s), "case {case}: the size of PREPARE messages should be less than {}", r0.quorum_size(&s));
            assert!(!s.cur().is_hash_locked(), "case {case}: block should not be locked");
            outcomes.push("preprepared");
            continue;
        }

        // core should have 2F+1 before Ceil2Nby3Block and Ceil(2N/3) after Ceil2Nby3Block PREPARE messages
        assert!(
            s.cur().prepares.size() as i64 >= r0.quorum_size(&s),
            "case {case}: the size of PREPARE messages should be larger than 2F+1 or ceil(2N/3): size {}",
            s.cur().commits.size()
        );

        // a message will be delivered to backend if ceil(2N/3)
        let sent = v0.sent_msgs.lock().unwrap();
        assert_eq!(sent.len(), 1, "case {case}: the Send() should be called once");

        // verify COMMIT messages
        let decoded_msg = Message::from_payload(&sent[0], None).expect("decodes");
        assert_eq!(decoded_msg.code, MSG_COMMIT, "case {case}: message code mismatch");
        let m: Subject = decoded_msg.decode().expect("decodes");
        assert_eq!(m, expected_subject, "case {case}: subject mismatch");
        assert!(s.cur().is_hash_locked(), "case {case}: block should be locked");
        outcomes.push("prepared");
    }
    // What each case ends in (the second "subject not match" case reaches StatePrepared, see
    // above).
    assert_eq!(outcomes, ["prepared", "error", "error", "prepared", "preprepared"]);
}

/// round is not checked for now
#[test]
fn test_verify_prepare() {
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
            // malicious package(lack of sequence): Go's nil Sequence cannot be held by a
            // `View`; the closest value (0) against the same round state.
            Some(ERR_INCONSISTENT_SUBJECT()),
            Subject { view: view(0, 0), digest: new_test_proposal().hash() },
            new_test_round_state(&view(1, 1), &val_set),
        ),
        (
            // wrong PREPARE message with same sequence but different round
            Some(ERR_INCONSISTENT_SUBJECT()),
            Subject { view: view(1, 0), digest: new_test_proposal().hash() },
            new_test_round_state(&view(0, 0), &val_set),
        ),
        (
            // wrong PREPARE message with same round but different sequence
            Some(ERR_INCONSISTENT_SUBJECT()),
            Subject { view: view(0, 1), digest: new_test_proposal().hash() },
            new_test_round_state(&view(0, 0), &val_set),
        ),
    ];
    let c = sys.backends[0].engine();
    for (i, (expected, prepare, round_state)) in cases.into_iter().enumerate() {
        let mut s = c.lock();
        s.current = Some(round_state);
        // Go only compares when an error is returned; the exact result is checked here.
        assert_eq!(c.verify_prepare(&s, &prepare, &peer).err(), expected, "result {i}: error mismatch");
    }
}
