//! Port of `ibft/core/request_test.go`.

use std::time::Duration;

use quorum_common::{Hash, U256};

use super::testbackend::*;
use crate::errors::{ERR_FUTURE_MESSAGE, ERR_INVALID_MESSAGE, ERR_OLD_MESSAGE};
use crate::events::{downcast, RequestEvent};
use crate::ibft_core::new_round_state;
use crate::ibft_types::STATE_ACCEPT_REQUEST;
use crate::types::Request;

#[test]
fn test_check_request_msg() {
    let c = bare_core(TestSystemBackend::bare(None));
    let mut s = c.lock();
    s.state = STATE_ACCEPT_REQUEST;
    s.current = Some(new_round_state(&view(0, 1), &new_test_validator_set(4), Hash::ZERO, None, None, None));

    // invalid request
    assert_eq!(c.check_request_msg(&s, None), Err(ERR_INVALID_MESSAGE()));
    // Go's second invalid case, a Request with a nil Proposal, cannot be built: `Request`
    // always holds a proposal.

    // old request
    let r = Request { proposal: make_block(0) };
    assert_eq!(c.check_request_msg(&s, Some(&r)), Err(ERR_OLD_MESSAGE()));

    // future request
    let r = Request { proposal: make_block(2) };
    assert_eq!(c.check_request_msg(&s, Some(&r)), Err(ERR_FUTURE_MESSAGE()));

    // current request
    let r = Request { proposal: make_block(1) };
    assert_eq!(c.check_request_msg(&s, Some(&r)), Ok(()));
}

#[test]
fn test_store_request_msg() {
    let c = bare_core(TestSystemBackend::bare(None));
    let mut s = c.lock();
    s.state = STATE_ACCEPT_REQUEST;
    s.current = Some(new_round_state(&view(0, 0), &new_test_validator_set(4), Hash::ZERO, None, None, None));
    let requests =
        [Request { proposal: make_block(1) }, Request { proposal: make_block(2) }, Request { proposal: make_block(3) }];

    c.store_request_msg(&s, requests[1].clone());
    c.store_request_msg(&s, requests[0].clone());
    c.store_request_msg(&s, requests[2].clone());
    assert_eq!(c.pending_requests.lock().unwrap().size(), requests.len(), "the size of pending requests mismatch");

    s.cur_mut().sequence = U256::from(3u64);

    c.subscribe_events();

    c.process_pending_requests(&s);

    {
        let events = c.events.lock().unwrap();
        match events.as_ref().unwrap().chan().recv_timeout(Duration::from_secs(2)) {
            Ok(ev) => {
                let e = downcast::<RequestEvent>(&ev).expect("unexpected event comes: not a RequestEvent");
                assert_eq!(e.proposal.number(), requests[2].proposal.number(), "the number of proposal mismatch");
            }
            Err(_) => panic!("unexpected timeout occurs"),
        }
    }
    // The two old requests were dropped, the current one posted: the queue is empty.
    assert!(c.pending_requests.lock().unwrap().empty());
    c.unsubscribe_events();
}
