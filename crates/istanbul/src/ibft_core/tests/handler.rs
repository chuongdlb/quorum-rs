//! Port of `ibft/core/handler_test.go`.

use quorum_common::Hash;

use super::testbackend::*;
use crate::errors::{ERR_FAILED_DECODE_COMMIT, ERR_FAILED_DECODE_PREPARE, ERR_FAILED_DECODE_PREPREPARE, ERR_INVALID_MESSAGE};
use crate::ibft_types::{encode, Message, MSG_COMMIT, MSG_PREPARE, MSG_PREPREPARE};
use crate::types::{Preprepare, Subject};

/// notice: the normal case have been tested in integration tests.
#[test]
fn test_handle_msg() {
    let n = 4u64;
    let f = 1u64;
    let sys = new_test_system_with_backend(n, f);

    let closer = sys.run(true);

    let v0 = &sys.backends[0];
    let r0 = v0.engine();
    let val = || v0.peers.as_ref().unwrap().get_by_address(&v0.address).1.unwrap();

    let m = encode(&Subject { view: view(0, 0), digest: Hash::from_string("1234567890") });
    // with a matched payload. msgPreprepare should match with *istanbul.Preprepare in normal case.
    let msg = Message { code: MSG_PREPREPARE, msg: m, address: v0.address, signature: Vec::new(), committed_seal: Vec::new() };
    assert_eq!(r0.handle_checked_msg(&mut r0.lock(), &msg, &val()), Err(ERR_FAILED_DECODE_PREPREPARE()));

    let m = encode(&Preprepare { view: view(0, 0), proposal: make_block(1) });
    // with a unmatched payload. msgPrepare should match with *istanbul.Subject in normal case.
    let msg = Message { code: MSG_PREPARE, msg: m, address: v0.address, signature: Vec::new(), committed_seal: Vec::new() };
    assert_eq!(r0.handle_checked_msg(&mut r0.lock(), &msg, &val()), Err(ERR_FAILED_DECODE_PREPARE()));

    let m = encode(&Preprepare { view: view(0, 0), proposal: make_block(2) });
    // with a unmatched payload. istanbul.MsgCommit should match with *istanbul.Subject in normal case.
    let msg = Message { code: MSG_COMMIT, msg: m, address: v0.address, signature: Vec::new(), committed_seal: Vec::new() };
    assert_eq!(r0.handle_checked_msg(&mut r0.lock(), &msg, &val()), Err(ERR_FAILED_DECODE_COMMIT()));

    let m = encode(&Preprepare { view: view(0, 0), proposal: make_block(3) });
    // invalid message code. message code is not exists in list
    let msg = Message { code: 99, msg: m, address: v0.address, signature: Vec::new(), committed_seal: Vec::new() };
    // Go only requires an error; it is ErrInvalidMessage.
    assert_eq!(r0.handle_checked_msg(&mut r0.lock(), &msg, &val()), Err(ERR_INVALID_MESSAGE()));

    // with malicious payload
    assert!(r0.handle_msg(&mut r0.lock(), &[1]).is_err(), "error mismatch: have nil, want an error");

    closer.close();
}
