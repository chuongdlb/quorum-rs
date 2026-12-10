//! A minimal Merkle-Patricia trie root computation over raw (unhashed) keys.
//!
//! `EVM.CalculateMerkleRoot` in Go builds a `trie.Trie` from `address -> RLP(state object)`
//! pairs and returns its root hash; this reproduces that root without needing the trie crate.

use quorum_common::{keccak256, Hash, EMPTY_ROOT_HASH};
use quorum_rlp::{append_bytes, encode_list};

fn nibbles(key: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(key.len() * 2);
    for b in key {
        out.push(b >> 4);
        out.push(b & 0x0f);
    }
    out
}

/// Hex-prefix encoding of a nibble path.
fn compact(path: &[u8], leaf: bool) -> Vec<u8> {
    let flag = if leaf { 2u8 } else { 0u8 };
    let mut out = Vec::with_capacity(path.len() / 2 + 1);
    let mut rest = path;
    if path.len() % 2 == 1 {
        out.push(((flag | 1) << 4) | path[0]);
        rest = &path[1..];
    } else {
        out.push(flag << 4);
    }
    for pair in rest.chunks(2) {
        out.push((pair[0] << 4) | pair[1]);
    }
    out
}

/// A child reference: inline RLP if shorter than 32 bytes, else the hash as a string.
fn append_ref(out: &mut Vec<u8>, node_rlp: &[u8]) {
    if node_rlp.len() < 32 {
        out.extend_from_slice(node_rlp);
    } else {
        append_bytes(out, &keccak256(node_rlp).0);
    }
}

type Entry = (Vec<u8>, Vec<u8>); // (nibbles, value)

fn build(entries: &[Entry], depth: usize) -> Vec<u8> {
    if entries.len() == 1 {
        let (k, v) = &entries[0];
        let mut out = Vec::new();
        encode_list(&mut out, |o| {
            append_bytes(o, &compact(&k[depth..], true));
            append_bytes(o, v);
        });
        return out;
    }
    // common prefix
    let first = &entries[0].0;
    let mut cp = first.len() - depth;
    for (k, _) in &entries[1..] {
        let mut i = 0;
        while i < cp && depth + i < k.len() && k[depth + i] == first[depth + i] {
            i += 1;
        }
        cp = i;
    }
    if cp > 0 {
        let child = build(entries, depth + cp);
        let mut out = Vec::new();
        encode_list(&mut out, |o| {
            append_bytes(o, &compact(&first[depth..depth + cp], false));
            append_ref(o, &child);
        });
        return out;
    }
    // branch
    let mut out = Vec::new();
    encode_list(&mut out, |o| {
        let mut idx = 0;
        for nib in 0u8..16 {
            let start = idx;
            while idx < entries.len() && entries[idx].0.len() > depth && entries[idx].0[depth] == nib {
                idx += 1;
            }
            // entries with an exhausted key sort first and are handled via the value slot
            if idx > start {
                let child = build(&entries[start..idx], depth + 1);
                append_ref(o, &child);
            } else {
                o.push(0x80);
            }
        }
        // value slot (only for keys ending exactly here; they sort first)
        o.push(0x80);
    });
    out
}

/// Root hash of the trie holding `entries` (key, value) pairs; keys are used as-is.
pub fn trie_root(entries: Vec<(Vec<u8>, Vec<u8>)>) -> Hash {
    let mut e: Vec<Entry> = entries.into_iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| (nibbles(&k), v)).collect();
    if e.is_empty() {
        return EMPTY_ROOT_HASH;
    }
    e.sort();
    e.dedup_by(|a, b| a.0 == b.0);
    keccak256(&build(&e, 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_and_single() {
        assert_eq!(trie_root(vec![]), EMPTY_ROOT_HASH);
        let r = trie_root(vec![(vec![1u8; 20], vec![2u8; 40])]);
        assert_ne!(r, EMPTY_ROOT_HASH);
    }
}
