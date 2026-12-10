//! Helpers shared by the ported `core/rawdb` tests.

use std::path::PathBuf;
use std::sync::Arc;

use quorum_common::{keccak256, Address, Hash, U256, EMPTY_ROOT_HASH};
use quorum_types::{Block, Header, TrieHasher, EMPTY_UNCLE_HASH};
use quorum_types::{Receipt, Transaction};

/// `testHasher` of `accessors_indexes_test.go`: keccak over key||value of every update (the
/// real hasher is the trie, which rawdb cannot import).
#[derive(Default)]
pub struct TestHasher {
    data: Vec<u8>,
}

impl TrieHasher for TestHasher {
    fn reset(&mut self) {
        self.data.clear();
    }
    fn update(&mut self, key: &[u8], value: &[u8]) {
        self.data.extend_from_slice(key);
        self.data.extend_from_slice(value);
    }
    fn hash(&mut self) -> Hash {
        keccak256(&self.data)
    }
}

/// Go `types.NewBlock(header, txs, nil, nil, newHasher())`.
pub fn new_block(header: &Header, txs: &[Arc<Transaction>]) -> Block {
    Block::new(header, txs, &[], &[], &mut TestHasher::default())
}

/// `&types.Header{Number: big.NewInt(n)}`
pub fn header_n(n: u64) -> Header {
    Header { number: U256::from(n), ..Default::default() }
}

/// A header with the empty-body markers the Go block storage tests use.
pub fn empty_block_header(number: u64, extra: &[u8]) -> Header {
    Header {
        number: U256::from(number),
        extra: extra.to_vec(),
        uncle_hash: EMPTY_UNCLE_HASH,
        tx_hash: EMPTY_ROOT_HASH,
        receipt_hash: EMPTY_ROOT_HASH,
        ..Default::default()
    }
}

/// `common.BytesToAddress(b)`
pub fn addr(b: &[u8]) -> Address {
    Address::from_slice(b)
}

pub fn tempdir(name: &str) -> PathBuf {
    let base = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
    let d = base.join(format!("ethdb-chain-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// `checkReceiptsRLP`: the consensus RLP of the two receipt lists must match.
pub fn check_receipts_rlp(have: &[Receipt], want: &[Receipt]) -> Result<(), String> {
    if have.len() != want.len() {
        return Err(format!("receipts sizes mismatch: have {}, want {}", have.len(), want.len()));
    }
    for (i, (h, w)) in have.iter().zip(want).enumerate() {
        let (rh, rw) = (quorum_rlp::encode(h), quorum_rlp::encode(w));
        if rh != rw {
            return Err(format!("receipt #{i}: receipt mismatch: have {}, want {}", hex::encode(rh), hex::encode(rw)));
        }
    }
    Ok(())
}
