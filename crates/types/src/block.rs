//! Port of the `Block` part of `core/types/block.go`.

use crate::bloom9::Bloom;
use crate::hashing::{derive_sha, TrieHasher};
use crate::header::*;
use crate::receipt::{create_bloom, Receipt};
use crate::transaction::Transaction;
use quorum_common::{Address, Hash, U256};
use quorum_rlp::{encode_list, Decodable, Encodable, ListDecoder};
use std::any::Any;
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

/// Block represents an entire block in the Ethereum blockchain.
pub struct Block {
    pub(crate) header: Header,
    pub(crate) uncles: Vec<Header>,
    pub(crate) transactions: Vec<Arc<Transaction>>,

    // caches
    hash: OnceLock<Hash>,
    size: OnceLock<f64>,

    /// These fields are used by package eth to track inter-peer block relay.
    pub received_at: Option<SystemTime>,
    pub received_from: Option<Arc<dyn Any + Send + Sync>>,
}

impl std::fmt::Debug for Block {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{{Header: {:?}}}", self.header)
    }
}

impl Clone for Block {
    fn clone(&self) -> Self {
        Block {
            header: self.header.clone(),
            uncles: self.uncles.clone(),
            transactions: self.transactions.clone(),
            hash: self.hash.clone(),
            size: self.size.clone(),
            received_at: self.received_at,
            received_from: self.received_from.clone(),
        }
    }
}

/// Blocks (Go `[]*Block`).
pub type Blocks = Vec<Arc<Block>>;

/// CalcUncleHash.
pub fn calc_uncle_hash(uncles: &[Header]) -> Hash {
    if uncles.is_empty() {
        return EMPTY_UNCLE_HASH;
    }
    let mut buf = Vec::new();
    encode_list(&mut buf, |o| uncles.iter().for_each(|u| u.rlp_append(o)));
    quorum_common::keccak256(&buf)
}

impl Block {
    fn raw(header: Header, uncles: Vec<Header>, transactions: Vec<Arc<Transaction>>) -> Block {
        Block { header, uncles, transactions, hash: OnceLock::new(), size: OnceLock::new(), received_at: None, received_from: None }
    }

    /// NewBlock creates a new block. The input data is copied, changes to header and to the
    /// field values will not affect the block.
    ///
    /// The values of TxHash, UncleHash, ReceiptHash and Bloom in header are ignored and set
    /// to values derived from the given txs, uncles and receipts.
    pub fn new<H: TrieHasher + ?Sized>(
        header: &Header,
        txs: &[Arc<Transaction>],
        uncles: &[Header],
        receipts: &[Receipt],
        hasher: &mut H,
    ) -> Block {
        let mut b = Block::raw(copy_header(header), Vec::new(), Vec::new());

        // TODO: panic if len(txs) != len(receipts)
        if txs.is_empty() {
            b.header.tx_hash = EMPTY_ROOT_HASH;
        } else {
            b.header.tx_hash = derive_sha(txs, hasher);
            b.transactions = txs.to_vec();
        }

        if receipts.is_empty() {
            b.header.receipt_hash = EMPTY_ROOT_HASH;
        } else {
            b.header.receipt_hash = derive_sha(receipts, hasher);
            b.header.bloom = create_bloom(receipts);
        }

        if uncles.is_empty() {
            b.header.uncle_hash = EMPTY_UNCLE_HASH;
        } else {
            b.header.uncle_hash = calc_uncle_hash(uncles);
            b.uncles = uncles.iter().map(copy_header).collect();
        }

        b
    }

    /// NewBlockWithHeader creates a block with the given header data. The header data is
    /// copied, changes to header and to the field values will not affect the block.
    pub fn new_with_header(header: &Header) -> Block {
        Block::raw(copy_header(header), Vec::new(), Vec::new())
    }

    pub fn uncles(&self) -> &[Header] {
        &self.uncles
    }

    pub fn transactions(&self) -> &[Arc<Transaction>] {
        &self.transactions
    }

    pub fn transaction(&self, hash: &Hash) -> Option<&Arc<Transaction>> {
        self.transactions.iter().find(|t| t.hash() == *hash)
    }

    pub fn number(&self) -> U256 {
        self.header.number
    }
    pub fn gas_limit(&self) -> u64 {
        self.header.gas_limit
    }
    pub fn gas_used(&self) -> u64 {
        self.header.gas_used
    }
    pub fn difficulty(&self) -> U256 {
        self.header.difficulty
    }
    pub fn time(&self) -> u64 {
        self.header.time
    }
    /// NumberU64 (Go `Number.Uint64()`: the low 64 bits).
    pub fn number_u64(&self) -> u64 {
        self.header.number.as_limbs()[0]
    }
    pub fn mix_digest(&self) -> Hash {
        self.header.mix_digest
    }
    pub fn nonce(&self) -> u64 {
        self.header.nonce.uint64()
    }
    pub fn bloom(&self) -> Bloom {
        self.header.bloom.clone()
    }
    pub fn coinbase(&self) -> Address {
        self.header.coinbase
    }
    pub fn root(&self) -> Hash {
        self.header.root
    }
    pub fn parent_hash(&self) -> Hash {
        self.header.parent_hash
    }
    pub fn tx_hash(&self) -> Hash {
        self.header.tx_hash
    }
    pub fn receipt_hash(&self) -> Hash {
        self.header.receipt_hash
    }
    pub fn uncle_hash(&self) -> Hash {
        self.header.uncle_hash
    }
    pub fn extra(&self) -> Vec<u8> {
        self.header.extra.clone()
    }

    /// Header returns a copy of the header.
    pub fn header(&self) -> Header {
        copy_header(&self.header)
    }

    /// Borrowing variant of [`Block::header`].
    pub fn header_ref(&self) -> &Header {
        &self.header
    }

    /// Body returns the non-header content of the block.
    pub fn body(&self) -> Body {
        Body { transactions: self.transactions.clone(), uncles: self.uncles.clone() }
    }

    fn append_ext(&self, out: &mut Vec<u8>) {
        encode_list(out, |o| {
            self.header.rlp_append(o);
            encode_list(o, |o| self.transactions.iter().for_each(|t| t.rlp_append(o)));
            encode_list(o, |o| self.uncles.iter().for_each(|u| u.rlp_append(o)));
        });
    }

    /// Size returns the true RLP encoded storage size of the block, either by encoding and
    /// returning it, or returning a previously cached value.
    pub fn size(&self) -> f64 {
        *self.size.get_or_init(|| {
            let mut buf = Vec::new();
            self.append_ext(&mut buf);
            buf.len() as f64
        })
    }

    /// SanityCheck can be used to prevent that unbounded fields are stuffed with junk data
    /// to add processing overhead.
    pub fn sanity_check(&self) -> Result<(), crate::Error> {
        self.header.sanity_check()
    }

    /// WithSeal returns a new block with the data from b but the header replaced with the
    /// sealed one.
    pub fn with_seal(&self, header: &Header) -> Block {
        Block::raw(header.clone(), self.uncles.clone(), self.transactions.clone())
    }

    /// WithBody returns a new block with the given transaction and uncle contents.
    pub fn with_body(&self, transactions: &[Arc<Transaction>], uncles: &[Header]) -> Block {
        Block::raw(copy_header(&self.header), uncles.iter().map(copy_header).collect(), transactions.to_vec())
    }

    /// Hash returns the keccak256 hash of b's header. The hash is computed on the first call
    /// and cached thereafter.
    pub fn hash(&self) -> Hash {
        *self.hash.get_or_init(|| self.header.hash())
    }
}

impl Encodable for Block {
    /// EncodeRLP serializes b into the Ethereum RLP block format.
    fn rlp_append(&self, out: &mut Vec<u8>) {
        self.append_ext(out)
    }
}

impl Decodable for Block {
    /// DecodeRLP decodes the Ethereum block format (`extblock`).
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let before = buf.len();
        let mut l = ListDecoder::new(buf)?;
        let header = Header::rlp_decode(l.buf())?;
        let txs = quorum_rlp::decode_vec::<Transaction>(l.buf())?;
        let uncles = quorum_rlp::decode_vec::<Header>(l.buf())?;
        l.finish()?;
        let consumed = before - buf.len();
        let b = Block::raw(header, uncles, txs.into_iter().map(Arc::new).collect());
        let _ = b.size.set(consumed as f64);
        Ok(b)
    }
}
