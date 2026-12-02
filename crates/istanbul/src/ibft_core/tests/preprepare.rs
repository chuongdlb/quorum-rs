//! Port of `ibft/core/preprepare_test.go`.

use std::sync::Arc;

use quorum_common::U256;
use quorum_consensus::Error;

use super::testbackend::*;
use crate::errors::{ERR_FUTURE_MESSAGE, ERR_NOT_FROM_PROPOSER, ERR_OLD_MESSAGE};
use crate::ibft_core::RoundChangeSet;
use crate::ibft_types::{encode, Message, MSG_COMMIT, MSG_PREPARE, MSG_PREPREPARE, STATE_ACCEPT_REQUEST, STATE_PREPARED, STATE_PREPREPARED};
use crate::types::{Preprepare, Proposal, Subject, View};

#[test]
fn test_handle_preprepare() {
    let n = 4u64; // replica 0 is the proposer, it will send messages to others
    let f = 1u64; // F does not affect tests

    struct Case {
        system: TestSystem,
        expected_request: Proposal,
        expected_err: Option<Error>,
        existing_block: bool,
    }

    let test_cases = vec![
        Case {
            // normal case
            system: {
                let sys = new_test_system_with_backend(n, f);
                for (i, backend) in sys.backends.iter().enumerate() {
                    let c = backend.engine();
                    let mut s = c.lock();
                    s.val_set = backend.peers.clone();
                    if i != 0 {
                        s.state = STATE_ACCEPT_REQUEST;
                    }
                }
                sys
            },
            expected_request: new_test_proposal(),
            expected_err: None,
            existing_block: false,
        },
        Case {
            // future message
            system: {
                let sys = new_test_system_with_backend(n, f);
                for (i, backend) in sys.backends.iter().enumerate() {
                    let c = backend.engine();
                    let mut s = c.lock();
                    s.val_set = backend.peers.clone();
                    if i != 0 {
                        s.state = STATE_ACCEPT_REQUEST;
                        // hack: force set subject that future message can be simulated
                        s.current = Some(new_test_round_state(&view(0, 0), s.vs()));
                    } else {
                        s.cur_mut().set_sequence(U256::from(10u64));
                    }
                }
                sys
            },
            expected_request: make_block(1),
            expected_err: Some(ERR_FUTURE_MESSAGE()),
            existing_block: false,
        },
        Case {
            // non-proposer
            system: {
                let mut sys = new_test_system_with_backend(n, f);
                // force remove replica 0, let replica 1 be the proposer
                sys.backends.remove(0);
                for (i, backend) in sys.backends.iter().enumerate() {
                    let c = backend.engine();
                    let mut s = c.lock();
                    s.val_set = backend.peers.clone();
                    if i != 0 {
                        // replica 0 is the proposer
                        s.state = STATE_PREPREPARED;
                    }
                }
                sys
            },
            expected_request: make_block(1),
            expected_err: Some(ERR_NOT_FROM_PROPOSER()),
            existing_block: false,
        },
        Case {
            // errOldMessage
            system: {
                let sys = new_test_system_with_backend(n, f);
                for (i, backend) in sys.backends.iter().enumerate() {
                    let c = backend.engine();
                    let mut s = c.lock();
                    s.val_set = backend.peers.clone();
                    if i != 0 {
                        s.state = STATE_PREPREPARED;
                        s.cur_mut().set_sequence(U256::from(10u64));
                        s.cur_mut().set_round(U256::from(10u64));
                    }
                }
                sys
            },
            expected_request: make_block(1),
            expected_err: Some(ERR_OLD_MESSAGE()),
            existing_block: false,
        },
    ];

    let mut outcomes = Vec::new();
    'outer: for (case, test) in test_cases.into_iter().enumerate() {
        let _closer = test.system.run(false);

        let v0 = &test.system.backends[0];
        let r0 = v0.engine();

        let cur_view = r0.lock().current_view();

        let preprepare = Preprepare { view: cur_view.clone(), proposal: test.expected_request.clone() };

        let mut handled = 0;
        for (i, v) in test.system.backends.iter().enumerate() {
            // i == 0 is primary backend, it is responsible for send PRE-PREPARE messages to others.
            if i == 0 {
                continue;
            }

            let c = v.engine();

            let m = encode(&preprepare);
            let (_, val) = r0.lock().vs().get_by_address(&v0.address);
            let val = val.expect("v0 is a validator");
            // run each backends and verify handlePreprepare function.
            let mut s = c.lock();
            if let Err(err) =
                c.handle_preprepare(&mut s, &Message { code: MSG_PREPREPARE, msg: m, address: v0.address, ..Default::default() }, &val)
            {
                assert_eq!(Some(err), test.expected_err, "case {case}: error mismatch");
                outcomes.push((case, "error"));
                continue 'outer;
            }

            assert_eq!(s.state, STATE_PREPREPARED, "case {case}: state mismatch");

            if !test.existing_block {
                assert_eq!(s.cur().subject().unwrap().view, cur_view, "case {case}: view mismatch");
            }

            // verify prepare messages
            let sent = v.sent_msgs.lock().unwrap();
            let decoded_msg = Message::from_payload(&sent[0], None).expect("decodes");

            let expected_code = if test.existing_block { MSG_COMMIT } else { MSG_PREPARE };
            assert_eq!(decoded_msg.code, expected_code, "case {case}: message code mismatch");

            let subject: Subject = decoded_msg.decode().expect("decodes");
            if !test.existing_block {
                assert_eq!(Some(subject), s.cur().subject(), "case {case}: subject mismatch");
            }
            handled += 1;
        }
        assert!(test.expected_err.is_none(), "case {case}: expected error {:?} did not occur", test.expected_err);
        assert_eq!(handled, 3, "case {case}: every replica handled the PRE-PREPARE");
        outcomes.push((case, "preprepared"));
    }
    assert_eq!(outcomes, [(0, "preprepared"), (1, "error"), (2, "error"), (3, "error")]);
}

#[test]
fn test_handle_preprepare_with_lock() {
    let n = 4u64; // replica 0 is the proposer, it will send messages to others
    let f = 1u64; // F does not affect tests
    let proposal = new_test_proposal();
    let mismatch_proposal = make_block(10);
    let new_system = || {
        let sys = new_test_system_with_backend(n, f);
        for (i, backend) in sys.backends.iter().enumerate() {
            let c = backend.engine();
            let mut s = c.lock();
            s.val_set = backend.peers.clone();
            if i != 0 {
                s.state = STATE_ACCEPT_REQUEST;
            }
            s.round_change_set = Some(RoundChangeSet::new(s.vs().clone()));
        }
        sys
    };

    let test_cases = vec![(new_system(), proposal.clone(), proposal.clone()), (new_system(), proposal.clone(), mismatch_proposal)];

    for (system, proposal, lock_proposal) in test_cases {
        let _closer = system.run(false);
        let v0 = &system.backends[0];
        let r0 = v0.engine();
        let cur_view = r0.lock().current_view();
        let preprepare = Preprepare { view: cur_view.clone(), proposal: proposal.clone() };
        let lock_preprepare = Preprepare { view: cur_view.clone(), proposal: lock_proposal.clone() };

        for (i, v) in system.backends.iter().enumerate() {
            // i == 0 is primary backend, it is responsible for send PRE-PREPARE messages to others.
            if i == 0 {
                continue;
            }

            let c = v.engine();
            let (_, val) = r0.lock().vs().get_by_address(&v0.address);
            let val = val.expect("v0 is a validator");
            let mut s = c.lock();
            s.cur_mut().set_preprepare(lock_preprepare.clone());
            s.cur_mut().lock_hash();
            let m = encode(&preprepare);
            assert_eq!(
                c.handle_preprepare(&mut s, &Message { code: MSG_PREPREPARE, msg: m, address: v0.address, ..Default::default() }, &val),
                Ok(()),
                "error mismatch"
            );
            if Arc::ptr_eq(&proposal, &lock_proposal) {
                assert_eq!(s.state, STATE_PREPARED, "state mismatch");
                assert_eq!(cur_view, s.current_view(), "view mismatch");
            } else {
                // Should stay at StateAcceptRequest
                assert_eq!(s.state, STATE_ACCEPT_REQUEST, "state mismatch");
                // Should have triggered a round change
                let expected_view = View { sequence: cur_view.sequence, round: U256::from(1u64) };
                assert_eq!(expected_view, s.current_view(), "view mismatch");
            }
        }
    }
}
