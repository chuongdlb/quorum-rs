//! Port of `ibft/core/roundstate_test.go`, plus checks of `roundState.EncodeRLP`/`DecodeRLP`
//! (not tested in Go).

use std::sync::Arc;

use quorum_common::{empty_hash, Hash, U256};
use quorum_rlp::{encode_list, Encodable};

use super::testbackend::*;
use crate::types::Request;

#[test]
fn test_lock_hash() {
    let sys = new_test_system_with_backend(1, 0);
    let mut rs = new_test_round_state(&view(0, 0), sys.backends[0].peers.as_ref().unwrap());
    assert!(empty_hash(&rs.get_locked_hash()), "error mismatch: have {}, want empty", rs.get_locked_hash());
    assert!(!rs.is_hash_locked(), "IsHashLocked should return false");

    // Lock
    let expected = rs.proposal().unwrap().hash();
    rs.lock_hash();
    assert_eq!(expected, rs.get_locked_hash(), "error mismatch");
    assert!(rs.is_hash_locked(), "IsHashLocked should return true");

    // Unlock
    rs.unlock_hash();
    assert!(empty_hash(&rs.get_locked_hash()), "error mismatch: have {}, want empty", rs.get_locked_hash());
    assert!(!rs.is_hash_locked(), "IsHashLocked should return false");

    // A locked hash the backend reports as a bad proposal does not count as locked.
    rs.lock_hash();
    rs.has_bad_proposal = Some(Arc::new(move |h: &Hash| *h == expected));
    assert!(!rs.is_hash_locked(), "a bad proposal must not be locked");
}

#[test]
fn test_round_state_rlp() {
    let vs = new_test_validator_set(1);
    let mut rs = new_test_round_state(&view(2, 7), &vs);
    rs.lock_hash();
    rs.pending_request = Some(Request { proposal: make_block(7) });

    // Go: [round, sequence, Preprepare, Prepares (no exported fields), Commits, lockedHash,
    // pendingRequest (a struct of one interface field)].
    let mut want = Vec::new();
    encode_list(&mut want, |o| {
        U256::from(2u64).rlp_append(o);
        U256::from(7u64).rlp_append(o);
        rs.preprepare.as_ref().unwrap().rlp_append(o);
        o.push(0xc0);
        o.push(0xc0);
        rs.locked_hash.rlp_append(o);
        encode_list(o, |o| make_block(7).rlp_append(o));
    });
    let enc = quorum_rlp::encode(&rs);
    assert_eq!(enc, want);

    // nil Preprepare / pendingRequest are empty lists.
    let mut empty = new_test_round_state(&view(0, 0), &vs);
    empty.preprepare = None;
    let enc_empty = quorum_rlp::encode(&empty);
    let mut want_empty = Vec::new();
    encode_list(&mut want_empty, |o| {
        U256::ZERO.rlp_append(o);
        U256::ZERO.rlp_append(o);
        o.push(0xc0);
        o.push(0xc0);
        o.push(0xc0);
        Hash::ZERO.rlp_append(o);
        o.push(0xc0);
    });
    assert_eq!(enc_empty, want_empty);

    // DecodeRLP of an EncodeRLP output fails (seven elements; Go decodes five exported fields).
    let mut target = new_test_round_state(&view(0, 0), &vs);
    let err = target.decode_rlp(&mut &enc[..]).unwrap_err();
    assert!(err.to_string().contains("too many elements"), "{err}");
    // An empty-list Preprepare does not decode (Go's pointer field has no "nil" tag).
    assert!(target.decode_rlp(&mut &enc_empty[..]).is_err());

    // The five-element form decodes and resets the unexported fields.
    let mut five = Vec::new();
    encode_list(&mut five, |o| {
        U256::from(3u64).rlp_append(o);
        U256::from(9u64).rlp_append(o);
        rs.preprepare.as_ref().unwrap().rlp_append(o);
        o.push(0xc0);
        o.push(0xc0);
    });
    target.lock_hash();
    target.pending_request = Some(Request { proposal: make_block(1) });
    target.decode_rlp(&mut &five[..]).unwrap();
    assert_eq!(target.round(), U256::from(3u64));
    assert_eq!(target.sequence(), U256::from(9u64));
    assert_eq!(target.proposal().unwrap().hash(), rs.proposal().unwrap().hash());
    assert!(empty_hash(&target.get_locked_hash()));
    assert!(target.pending_request.is_none());
    assert_eq!(target.prepares.size(), 0);
}
