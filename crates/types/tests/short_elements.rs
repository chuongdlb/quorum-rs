//! Regression tests for audit finding W-1 on the real types: a list whose element lacks its
//! last field must be rejected (Go: "too few elements for types.X"), wherever the short
//! element sits. Before the fix the list was silently truncated, e.g. a block body with five
//! transactions of which the last lacked v/r/s decoded as a body with four.

use quorum_rlp::{decode, decode_vec, encode, Decodable, Encodable, Kind};
use quorum_types::{AccessTuple, Body, Header, Log, LogForStorage, ReceiptForStorage, Transaction};

fn wrap_list(items: &[Vec<u8>]) -> Vec<u8> {
    let body: Vec<u8> = items.concat();
    let mut out = Vec::new();
    quorum_rlp::append_header(&mut out, body.len(), true);
    out.extend_from_slice(&body);
    out
}

fn items(list: &[u8]) -> Vec<Vec<u8>> {
    let (mut payload, rest) = quorum_rlp::split_list(list).expect("a list");
    assert!(rest.is_empty());
    let mut out = Vec::new();
    while !payload.is_empty() {
        let (_kind, _content, rest): (Kind, &[u8], &[u8]) = quorum_rlp::split(payload).unwrap();
        out.push(payload[..payload.len() - rest.len()].to_vec());
        payload = rest;
    }
    out
}

/// The encoding of `list` without its last field.
fn drop_last_field(list: &[u8]) -> Vec<u8> {
    let mut it = items(list);
    assert!(it.len() >= 2);
    it.pop();
    wrap_list(&it)
}

fn bytes(b: &[u8]) -> Vec<u8> {
    encode(&b.to_vec())
}

fn legacy_tx() -> Vec<u8> {
    // [nonce, gasPrice, gas, to, value, data, v, r, s]
    wrap_list(&[
        bytes(&[1]),
        bytes(&[1]),
        bytes(&[0x52, 0x08]),
        bytes(&[0x11; 20]),
        bytes(&[1]),
        bytes(&[]),
        bytes(&[0x1b]),
        bytes(&[1]),
        bytes(&[1]),
    ])
}

fn check<T: Decodable + std::fmt::Debug>(name: &str, good: &[u8]) {
    decode::<T>(good).unwrap_or_else(|e| panic!("{name}: the reference encoding must decode: {e}"));
    let short = drop_last_field(good);
    assert!(decode::<T>(&short).is_err(), "{name}: a single short value must be rejected");
    for (label, list) in [
        ("short last", vec![good.to_vec(), short.clone()]),
        ("short first", vec![short.clone(), good.to_vec()]),
        ("short middle", vec![good.to_vec(), short.clone(), good.to_vec()]),
        ("short only", vec![short.clone()]),
    ] {
        let enc = wrap_list(&list);
        match decode_vec::<T>(&mut &enc[..]) {
            Err(e) => assert!(e.to_string().contains("too few elements"), "{name}, {label}: {e}"),
            Ok(v) => panic!("{name}, {label}: accepted as a list of {} element(s)", v.len()),
        }
    }
    let ok = wrap_list(&[good.to_vec(), good.to_vec()]);
    assert_eq!(decode_vec::<T>(&mut &ok[..]).unwrap().len(), 2, "{name}");
}

fn enc<T: Encodable>(v: &T) -> Vec<u8> {
    encode(v)
}

#[test]
fn transactions() {
    check::<Transaction>("Transaction", &legacy_tx());
}

#[test]
fn headers() {
    check::<Header>("Header", &enc(&Header::default()));
}

#[test]
fn logs() {
    check::<Log>("Log", &enc(&Log::default()));
    check::<LogForStorage>("LogForStorage", &enc(&LogForStorage::default()));
}

#[test]
fn access_tuples() {
    let t = wrap_list(&[bytes(&[0x22; 20]), wrap_list(&[bytes(&[0x33; 32])])]);
    check::<AccessTuple>("AccessTuple", &t);
}

#[test]
fn stored_receipts() {
    check::<ReceiptForStorage>("ReceiptForStorage", &enc(&ReceiptForStorage::default()));
}

/// The path from the audit: a block body whose last transaction lacks v, r and s.
#[test]
fn block_body_with_a_short_last_transaction() {
    let tx = legacy_tx();
    let mut short = items(&tx);
    short.truncate(6);
    let short = wrap_list(&short);
    let good_body = wrap_list(&[wrap_list(&[tx.clone(), tx.clone()]), wrap_list(&[])]);
    assert_eq!(decode::<Body>(&good_body).unwrap().transactions.len(), 2);
    for txs in [vec![tx.clone(), short.clone()], vec![short.clone(), tx.clone()], vec![tx.clone(), tx.clone(), tx.clone(), tx.clone(), short.clone()]] {
        let body = wrap_list(&[wrap_list(&txs), wrap_list(&[])]);
        assert!(decode::<Body>(&body).is_err(), "body with {} transactions, one short, was accepted", txs.len());
    }
    // a short uncle header
    let h = enc(&Header::default());
    let body = wrap_list(&[wrap_list(&[]), wrap_list(&[h.clone(), drop_last_field(&h)])]);
    assert!(decode::<Body>(&body).is_err());
}
