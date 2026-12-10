//! Port of `core/types/hashing.go`.

use quorum_common::{keccak256, Hash};
use quorum_rlp::{append_uint_be, Encodable};

/// `rlpHash(x)`: Keccak-256 of the RLP encoding of `x`.
pub fn rlp_hash<T: Encodable + ?Sized>(x: &T) -> Hash {
    let mut buf = Vec::with_capacity(128);
    x.rlp_append(&mut buf);
    keccak256(&buf)
}

/// `prefixedRlpHash(prefix, x)`: Keccak-256 of `prefix || rlp(x)` (typed transactions).
pub fn prefixed_rlp_hash<T: Encodable + ?Sized>(prefix: u8, x: &T) -> Hash {
    let mut buf = Vec::with_capacity(128);
    buf.push(prefix);
    x.rlp_append(&mut buf);
    keccak256(&buf)
}

/// Hash of an already assembled encoding (`rlpHash` of a hand-built `[]interface{}`).
pub(crate) fn hash_bytes(b: &[u8]) -> Hash {
    keccak256(b)
}

/// TrieHasher is the tool used to calculate the hash of derivable list.
/// This is internal, do not use. (The `storage` crate's stack trie implements it.)
pub trait TrieHasher {
    fn reset(&mut self);
    fn update(&mut self, key: &[u8], value: &[u8]);
    fn hash(&mut self) -> Hash;
}

/// DerivableList is the input to DeriveSha.
/// It is implemented by the 'Transactions' and 'Receipts' types.
pub trait DerivableList {
    fn len(&self) -> usize;
    /// Appends the `i`'th element's encoding to `w`.
    fn encode_index(&self, i: usize, w: &mut Vec<u8>);
}

/// DeriveSha creates the tree hashes of transactions and receipts in a block header.
pub fn derive_sha<L: DerivableList + ?Sized, H: TrieHasher + ?Sized>(list: &L, hasher: &mut H) -> Hash {
    hasher.reset();

    let mut value_buf: Vec<u8> = Vec::new();
    let mut index_buf: Vec<u8> = Vec::new();
    let n = list.len();
    let mut update = |hasher: &mut H, i: usize| {
        index_buf.clear();
        append_uint_be(&mut index_buf, &(i as u64).to_be_bytes());
        value_buf.clear();
        list.encode_index(i, &mut value_buf);
        hasher.update(&index_buf, &value_buf);
    };

    // StackTrie requires values to be inserted in increasing hash order, which is not the
    // order that `list` provides hashes in. This insertion sequence ensures that the
    // order is correct.
    let mut i = 1;
    while i < n && i <= 0x7f {
        update(hasher, i);
        i += 1;
    }
    if n > 0 {
        update(hasher, 0);
    }
    let mut i = 0x80;
    while i < n {
        update(hasher, i);
        i += 1;
    }
    hasher.hash()
}
