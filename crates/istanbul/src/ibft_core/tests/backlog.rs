//! Port of `ibft/core/backlog_test.go`.

use std::sync::mpsc::RecvTimeoutError;
use std::time::Duration;

use quorum_common::Hash;

use super::testbackend::*;
use crate::errors::{ERR_FUTURE_MESSAGE, ERR_INVALID_MESSAGE};
use crate::events::downcast;
use crate::ibft_core::events::BacklogEvent;
use crate::ibft_core::new_round_state;
use crate::ibft_types::{
    encode, Message, State, MSG_COMMIT, MSG_PREPARE, MSG_PREPREPARE, MSG_ROUND_CHANGE, STATE_ACCEPT_REQUEST, STATE_COMMITTED,
    STATE_PREPARED, STATE_PREPREPARED,
};
use crate::types::{Preprepare, Subject};

#[test]
fn test_check_message() {
    let c = bare_core(TestSystemBackend::bare(None));
    let mut s = c.lock();
    s.state = STATE_ACCEPT_REQUEST;
    s.current = Some(new_round_state(&view(0, 1), &new_test_validator_set(4), Hash::ZERO, None, None, None));

    // invalid view format
    assert_eq!(c.check_message(&s, MSG_PREPREPARE, None), Err(ERR_INVALID_MESSAGE()));

    let test_states = [STATE_ACCEPT_REQUEST, STATE_PREPREPARED, STATE_PREPARED, STATE_COMMITTED];
    let test_code = [MSG_PREPREPARE, MSG_PREPARE, MSG_COMMIT, MSG_ROUND_CHANGE];

    // future sequence
    let v = view(0, 2);
    for st in test_states {
        s.state = st;
        for code in test_code {
            assert_eq!(c.check_message(&s, code, Some(&v)), Err(ERR_FUTURE_MESSAGE()), "state {st} code {code}");
        }
    }

    // future round
    let v = view(1, 1);
    for st in test_states {
        s.state = st;
        for code in test_code {
            let err = c.check_message(&s, code, Some(&v));
            if code == MSG_ROUND_CHANGE {
                assert_eq!(err, Ok(()), "state {st} code {code}");
            } else {
                assert_eq!(err, Err(ERR_FUTURE_MESSAGE()), "state {st} code {code}");
            }
        }
    }

    // current view but waiting for round change
    let v = view(0, 1);
    s.waiting_for_round_change = true;
    for st in test_states {
        s.state = st;
        for code in test_code {
            let err = c.check_message(&s, code, Some(&v));
            if code == MSG_ROUND_CHANGE {
                assert_eq!(err, Ok(()), "state {st} code {code}");
            } else {
                assert_eq!(err, Err(ERR_FUTURE_MESSAGE()), "state {st} code {code}");
            }
        }
    }
    s.waiting_for_round_change = false;

    let v = s.current_view();
    // current view, state = StateAcceptRequest
    s.state = STATE_ACCEPT_REQUEST;
    for code in test_code {
        let err = c.check_message(&s, code, Some(&v));
        if code == MSG_ROUND_CHANGE || code == MSG_PREPREPARE {
            assert_eq!(err, Ok(()), "code {code}");
        } else {
            assert_eq!(err, Err(ERR_FUTURE_MESSAGE()), "code {code}");
        }
    }

    // current view, state = StatePreprepared, StatePrepared, StateCommitted
    for st in [STATE_PREPREPARED, STATE_PREPARED, STATE_COMMITTED] {
        s.state = st;
        for code in test_code {
            assert_eq!(c.check_message(&s, code, Some(&v)), Ok(()), "state {st} code {code}");
        }
    }
}

#[test]
fn test_store_backlog() {
    let c = bare_core(TestSystemBackend::bare(None));
    let mut s = c.lock();
    s.val_set = Some(new_test_validator_set(1));
    let v = view(10, 10);
    let p = s.vs().get_by_index(0).unwrap();
    let pop = |addr| c.backlogs.lock().unwrap().get_mut(&addr).expect("backlog exists").pop_item();

    // push preprepare msg
    let preprepare = Preprepare { view: v.clone(), proposal: make_block(1) };
    let m = Message { code: MSG_PREPREPARE, msg: encode(&preprepare), ..Default::default() };
    c.store_backlog(&s, m.clone(), &p);
    assert_eq!(pop(p.address()), m);

    // push prepare msg
    let subject = Subject { view: v.clone(), digest: Hash::from_string("1234567890") };
    let subject_payload = encode(&subject);
    let m = Message { code: MSG_PREPARE, msg: subject_payload.clone(), ..Default::default() };
    c.store_backlog(&s, m.clone(), &p);
    assert_eq!(pop(p.address()), m);

    // push commit msg
    let m = Message { code: MSG_COMMIT, msg: subject_payload.clone(), ..Default::default() };
    c.store_backlog(&s, m.clone(), &p);
    assert_eq!(pop(p.address()), m);

    // push roundChange msg
    let m = Message { code: MSG_ROUND_CHANGE, msg: subject_payload, ..Default::default() };
    c.store_backlog(&s, m.clone(), &p);
    assert_eq!(pop(p.address()), m);
}

#[test]
fn test_process_future_backlog() {
    let c = bare_core(TestSystemBackend::bare(None));
    let mut s = c.lock();
    s.val_set = Some(new_test_validator_set(1));
    s.current = Some(new_round_state(&view(0, 1), &new_test_validator_set(4), Hash::ZERO, None, None, None));
    s.state = STATE_ACCEPT_REQUEST;
    c.subscribe_events();

    let v = view(10, 10);
    let p = s.vs().get_by_index(0).unwrap();
    // push a future msg
    let subject = Subject { view: v, digest: Hash::from_string("1234567890") };
    let m = Message { code: MSG_COMMIT, msg: encode(&subject), ..Default::default() };
    c.store_backlog(&s, m, &p);
    c.process_backlog(&s);

    {
        let events = c.events.lock().unwrap();
        match events.as_ref().unwrap().chan().recv_timeout(Duration::from_secs(2)) {
            Ok(e) => panic!("unexpected events comes: {:?}", downcast::<BacklogEvent>(&e)),
            Err(RecvTimeoutError::Timeout) => {} // success
            Err(RecvTimeoutError::Disconnected) => panic!("subscription closed"),
        }
    }
    // The future message is still in the backlog (pushed back).
    assert_eq!(c.backlogs.lock().unwrap().get(&p.address()).unwrap().size(), 1);
    c.unsubscribe_events();
}

#[test]
fn test_process_backlog() {
    let v = view(0, 1);
    let preprepare = Preprepare { view: v.clone(), proposal: make_block(1) };
    let preprepare_payload = encode(&preprepare);

    let subject = Subject { view: v, digest: Hash::from_string("1234567890") };
    let subject_payload = encode(&subject);

    let msgs = [
        Message { code: MSG_PREPREPARE, msg: preprepare_payload, ..Default::default() },
        Message { code: MSG_PREPARE, msg: subject_payload.clone(), ..Default::default() },
        Message { code: MSG_COMMIT, msg: subject_payload.clone(), ..Default::default() },
        Message { code: MSG_ROUND_CHANGE, msg: subject_payload, ..Default::default() },
    ];
    for msg in msgs {
        test_process_backlog_msg(msg);
    }
}

/// Go `testProcessBacklog`.
fn test_process_backlog_msg(msg: Message) {
    let vset = new_test_validator_set(1);
    let c = bare_core(TestSystemBackend::bare(Some(vset.clone())));
    let mut s = c.lock();
    s.val_set = Some(vset.clone());
    s.state = State(msg.code);
    s.current = Some(new_round_state(&view(0, 1), &new_test_validator_set(4), Hash::ZERO, None, None, None));
    c.subscribe_events();

    c.store_backlog(&s, msg.clone(), &vset.get_by_index(0).unwrap());
    c.process_backlog(&s);

    {
        let events = c.events.lock().unwrap();
        match events.as_ref().unwrap().chan().recv_timeout(Duration::from_secs(2)) {
            Ok(ev) => {
                let e = downcast::<BacklogEvent>(&ev).expect("unexpected event comes: not a backlogEvent");
                assert_eq!(e.msg.code, msg.code, "message code mismatch");
                // success
            }
            Err(_) => panic!("unexpected timeout occurs"),
        }
    }
    c.unsubscribe_events();
}
