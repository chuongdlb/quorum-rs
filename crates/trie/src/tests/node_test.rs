//! Port of `trie/node_test.go` plus `TestDecodeNode` from `trie_test.go`.
use crate::node::{decode_node, DecodeError};
use quorum_rlp::{append_bytes, encode_list};

fn new_test_full_node(v: &[u8]) -> Vec<Vec<u8>> {
    let mut data: Vec<Vec<u8>> = (0..16).map(|i| vec![(i + 1) as u8; 32]).collect();
    data.push(v.to_vec());
    data
}

fn enc_list(items: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    encode_list(&mut out, |o| {
        for it in items {
            append_bytes(o, it);
        }
    });
    out
}

/// Encodes `items` where the element at `idx` is the already encoded `raw` value.
fn enc_list_with_raw(items: &[Vec<u8>], idx: usize, raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    encode_list(&mut out, |o| {
        for (i, it) in items.iter().enumerate() {
            if i == idx {
                o.extend_from_slice(raw);
            } else {
                append_bytes(o, it);
            }
        }
    });
    out
}

#[test]
fn test_decode_nested_node() {
    let full = new_test_full_node(b"fullnode");
    let mut data: Vec<Vec<u8>> = (0..16).map(|_| vec![]).collect();
    data.push(b"subnode".to_vec());
    let nested = enc_list(&data);
    let buf = enc_list_with_raw(&full, 15, &nested);
    decode_node(None, &buf).unwrap_or_else(|e| panic!("decode nested full node err: {e}"));
}

#[test]
fn test_decode_full_node_wrong_size_child() {
    let mut full = new_test_full_node(b"wrongsizechild");
    full[0] = b"00".to_vec();
    let buf = enc_list(&full);
    let r: Result<_, DecodeError> = decode_node(None, &buf);
    assert!(r.is_err(), "decodeNode returned wrong err");
}

#[test]
fn test_decode_full_node_wrong_nested_full_node() {
    let full = new_test_full_node(b"fullnode");
    let mut data: Vec<Vec<u8>> = (0..16).map(|_| b"123456".to_vec()).collect();
    data.push(b"subnode".to_vec());
    let nested = enc_list(&data);
    let buf = enc_list_with_raw(&full, 15, &nested);
    assert!(decode_node(None, &buf).is_err());
}

#[test]
fn test_decode_full_node() {
    let full = new_test_full_node(b"decodefullnode");
    let buf = enc_list(&full);
    decode_node(None, &buf).unwrap_or_else(|e| panic!("decode full node err: {e}"));
}

/// Go `TestDecodeNode` (5M iterations of random hash/elems, must never panic).
#[test]
fn test_decode_node() {
    let mut r = super::gorand::Rand::new(42);
    for _ in 0..5_000_000 {
        let elems = r.bytes(20);
        let _ = decode_node(None, &elems);
    }
}
