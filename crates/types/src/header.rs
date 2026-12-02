//! Port of the `Header`, `BlockNonce` and `Body` parts of `core/types/block.go` and of
//! `gen_header_json.go`.

use crate::bloom9::Bloom;
use crate::error::Error;
use crate::hashing::rlp_hash;
use crate::istanbul::{filtered_header, qbft_filtered_header_with_round, ISTANBUL_DIGEST};
use crate::jsonutil::*;
use crate::transaction::Transaction;
use quorum_common::{hexutil, keccak256, Address, Hash, U256};
use quorum_rlp::{append_bytes, encode_list, Decodable, Encodable, ListDecoder};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use std::sync::Arc;

pub use quorum_common::EMPTY_ROOT_HASH;

/// `EmptyUncleHash = rlpHash([]*Header(nil))`: Keccak-256 of the empty RLP list.
pub const EMPTY_UNCLE_HASH: Hash = Hash([
    0x1d, 0xcc, 0x4d, 0xe8, 0xde, 0xc7, 0x5d, 0x7a, 0xab, 0x85, 0xb5, 0x67, 0xb6, 0xcc, 0xd4, 0x1a, 0xd3, 0x12, 0x45, 0x1b, 0x94, 0x8a, 0x74,
    0x13, 0xf0, 0xa1, 0x42, 0xfd, 0x40, 0xd4, 0x93, 0x47,
]);

/// A BlockNonce is a 64-bit hash which proves (combined with the mix-hash) that a
/// sufficient amount of computation has been carried out on a block.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct BlockNonce(pub [u8; 8]);

/// EncodeNonce converts the given integer to a block nonce.
pub fn encode_nonce(i: u64) -> BlockNonce {
    BlockNonce(i.to_be_bytes())
}

impl BlockNonce {
    /// Uint64 returns the integer value of a block nonce.
    pub fn uint64(&self) -> u64 {
        u64::from_be_bytes(self.0)
    }

    /// Go `BlockNonce.UnmarshalText` (`hexutil.UnmarshalFixedText("BlockNonce", ...)`); the
    /// error is the final Go message text.
    pub fn from_text(s: &str) -> Result<BlockNonce, String> {
        match unmarshal_fixed_text("BlockNonce", s, 8) {
            Ok(b) => {
                let mut n = [0u8; 8];
                n.copy_from_slice(&b);
                Ok(BlockNonce(n))
            }
            Err(FixedErr::Plain(m)) => Err(m),
            Err(FixedErr::Dec(e)) => Err(e.to_string()),
        }
    }
}

impl Serialize for BlockNonce {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&hexutil::encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for BlockNonce {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = <std::borrow::Cow<'de, str>>::deserialize(d)?;
        BlockNonce::from_text(&s).map_err(serde::de::Error::custom)
    }
}

impl Encodable for BlockNonce {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        append_bytes(out, &self.0);
    }
}

impl Decodable for BlockNonce {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        quorum_rlp::decode_fixed::<8>(buf).map(BlockNonce)
    }
}

/// Header represents a block header in the Ethereum blockchain.
///
/// `difficulty` and `number` are `*big.Int` in Go; they are plain (never nil) `U256` here.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Header {
    pub parent_hash: Hash,
    pub uncle_hash: Hash,
    pub coinbase: Address,
    pub root: Hash,
    pub tx_hash: Hash,
    pub receipt_hash: Hash,
    pub bloom: Bloom,
    pub difficulty: U256,
    pub number: U256,
    pub gas_limit: u64,
    pub gas_used: u64,
    pub time: u64,
    pub extra: Vec<u8>,
    pub mix_digest: Hash,
    pub nonce: BlockNonce,
}

/// `unsafe.Sizeof(Header{})` on a 64-bit platform.
const HEADER_SIZE: usize = 544;

impl Header {
    /// Hash returns the block hash of the header, which is simply the keccak256 hash of its
    /// RLP encoding.
    pub fn hash(&self) -> Hash {
        // If the mix digest is equivalent to the predefined Istanbul digest, use Istanbul
        // specific hash calculation.
        if self.mix_digest == ISTANBUL_DIGEST {
            // Seal is reserved in extra-data. To prove block is signed by the proposer.
            if let Some(istanbul_header) = filtered_header(self) {
                return rlp_hash(&istanbul_header);
            }
        }
        rlp_hash(self)
    }

    /// Size returns the approximate memory used by all internal contents. It is used to
    /// approximate and limit the memory consumption of various caches.
    pub fn size(&self) -> f64 {
        (HEADER_SIZE + self.extra.len() + (self.difficulty.bit_len() + self.number.bit_len()) / 8) as f64
    }

    /// SanityCheck checks a few basic things -- these checks are way beyond what any 'sane'
    /// production values should hold, and can mainly be used to prevent that the unbounded
    /// fields are stuffed with junk data to add processing overhead.
    pub fn sanity_check(&self) -> Result<(), Error> {
        if self.number.bit_len() > 64 {
            return Err(Error::Msg(format!("too large block number: bitlen {}", self.number.bit_len())));
        }
        let diff_len = self.difficulty.bit_len();
        if diff_len > 80 {
            return Err(Error::Msg(format!("too large block difficulty: bitlen {diff_len}")));
        }
        let e_len = self.extra.len();
        if e_len > 100 * 1024 {
            return Err(Error::Msg(format!("too large block extradata: size {e_len}")));
        }
        Ok(())
    }

    /// QBFTHashWithRoundNumber gets the hash of the Header with Only commit seal set to its
    /// null value. (A nil filtered header hashes as the empty list, like Go's nil pointer.)
    pub fn qbft_hash_with_round_number(&self, round: u32) -> Hash {
        match qbft_filtered_header_with_round(self, round) {
            Some(h) => rlp_hash(&h),
            None => keccak256(&[0xc0]),
        }
    }

    /// EmptyBody returns true if there is no additional 'body' to complete the header that
    /// is: no transactions and no uncles.
    pub fn empty_body(&self) -> bool {
        self.tx_hash == EMPTY_ROOT_HASH && self.uncle_hash == EMPTY_UNCLE_HASH
    }

    /// EmptyReceipts returns true if there are no receipts for this header/block.
    pub fn empty_receipts(&self) -> bool {
        self.receipt_hash == EMPTY_ROOT_HASH
    }
}

/// CopyHeader creates a deep copy of a block header to prevent side effects from modifying
/// a header variable.
pub fn copy_header(h: &Header) -> Header {
    h.clone()
}

impl Encodable for Header {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_list(out, |o| {
            self.parent_hash.rlp_append(o);
            self.uncle_hash.rlp_append(o);
            self.coinbase.rlp_append(o);
            self.root.rlp_append(o);
            self.tx_hash.rlp_append(o);
            self.receipt_hash.rlp_append(o);
            self.bloom.rlp_append(o);
            self.difficulty.rlp_append(o);
            self.number.rlp_append(o);
            self.gas_limit.rlp_append(o);
            self.gas_used.rlp_append(o);
            self.time.rlp_append(o);
            self.extra.rlp_append(o);
            self.mix_digest.rlp_append(o);
            self.nonce.rlp_append(o);
        });
    }
}

impl Decodable for Header {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let mut l = ListDecoder::new(buf)?;
        let h = Header {
            parent_hash: l.next()?,
            uncle_hash: l.next()?,
            coinbase: l.next()?,
            root: l.next()?,
            tx_hash: l.next()?,
            receipt_hash: l.next()?,
            bloom: l.next()?,
            difficulty: l.next()?,
            number: l.next()?,
            gas_limit: l.next()?,
            gas_used: l.next()?,
            time: l.next()?,
            extra: l.next()?,
            mix_digest: l.next()?,
            nonce: l.next()?,
        };
        l.finish()?;
        Ok(h)
    }
}

impl Serialize for Header {
    /// Go `Header.MarshalJSON` (includes the computed `hash`).
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(None)?;
        m.serialize_entry("parentHash", &self.parent_hash)?;
        m.serialize_entry("sha3Uncles", &self.uncle_hash)?;
        m.serialize_entry("miner", &self.coinbase)?;
        m.serialize_entry("stateRoot", &self.root)?;
        m.serialize_entry("transactionsRoot", &self.tx_hash)?;
        m.serialize_entry("receiptsRoot", &self.receipt_hash)?;
        m.serialize_entry("logsBloom", &self.bloom)?;
        m.serialize_entry("difficulty", &hexutil::encode_u256(&self.difficulty))?;
        m.serialize_entry("number", &hexutil::encode_u256(&self.number))?;
        m.serialize_entry("gasLimit", &hexutil::encode_u64(self.gas_limit))?;
        m.serialize_entry("gasUsed", &hexutil::encode_u64(self.gas_used))?;
        m.serialize_entry("timestamp", &hexutil::encode_u64(self.time))?;
        m.serialize_entry("extraData", &hexutil::encode(&self.extra))?;
        m.serialize_entry("mixHash", &self.mix_digest)?;
        m.serialize_entry("nonce", &self.nonce)?;
        m.serialize_entry("hash", &self.hash())?;
        m.end()
    }
}

impl Header {
    /// Go `Header.UnmarshalJSON` (the `hash` key is ignored).
    pub fn from_json_value(v: &Value) -> Result<Header, String> {
        let o = Obj::new(v, "Header")?;
        let parent_hash = o.hash("parentHash")?;
        let uncle_hash = o.hash("sha3Uncles")?;
        let coinbase = o.address("miner")?;
        let root = o.hash("stateRoot")?;
        let tx_hash = o.hash("transactionsRoot")?;
        let receipt_hash = o.hash("receiptsRoot")?;
        let bloom = match o.get("logsBloom") {
            None => None,
            Some(Value::String(s)) => Some(Bloom::from_text(s)?),
            Some(v) => return Err(type_error(kind(v), "Header", "logsBloom", "types.Bloom")),
        };
        let difficulty = o.hex_big("difficulty")?;
        let number = o.hex_big("number")?;
        let gas_limit = o.hex_u64("gasLimit", "hexutil.Uint64")?;
        let gas_used = o.hex_u64("gasUsed", "hexutil.Uint64")?;
        let time = o.hex_u64("timestamp", "hexutil.Uint64")?;
        let extra = o.hex_bytes("extraData")?;
        let mix_digest = o.hash("mixHash")?;
        let nonce = match o.get("nonce") {
            None => None,
            Some(Value::String(s)) => Some(BlockNonce::from_text(s)?),
            Some(v) => return Err(type_error(kind(v), "Header", "nonce", "types.BlockNonce")),
        };

        let req = |f: &str| format!("missing required field '{f}' for Header");
        Ok(Header {
            parent_hash: parent_hash.ok_or_else(|| req("parentHash"))?,
            uncle_hash: uncle_hash.ok_or_else(|| req("sha3Uncles"))?,
            coinbase: coinbase.ok_or_else(|| req("miner"))?,
            root: root.ok_or_else(|| req("stateRoot"))?,
            tx_hash: tx_hash.ok_or_else(|| req("transactionsRoot"))?,
            receipt_hash: receipt_hash.ok_or_else(|| req("receiptsRoot"))?,
            bloom: bloom.ok_or_else(|| req("logsBloom"))?,
            difficulty: difficulty.ok_or_else(|| req("difficulty"))?,
            number: number.ok_or_else(|| req("number"))?,
            gas_limit: gas_limit.ok_or_else(|| req("gasLimit"))?,
            gas_used: gas_used.ok_or_else(|| req("gasUsed"))?,
            time: time.ok_or_else(|| req("timestamp"))?,
            extra: extra.ok_or_else(|| req("extraData"))?,
            mix_digest: mix_digest.unwrap_or_default(),
            nonce: nonce.unwrap_or_default(),
        })
    }
}

impl<'de> Deserialize<'de> for Header {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = Value::deserialize(d)?;
        Header::from_json_value(&v).map_err(serde::de::Error::custom)
    }
}

/// Body is a simple (mutable, non-safe) data container for storing and moving a block's
/// data contents (transactions and uncles) together.
#[derive(Clone, Debug, Default)]
pub struct Body {
    pub transactions: Vec<Arc<Transaction>>,
    pub uncles: Vec<Header>,
}

impl Encodable for Body {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_list(out, |o| {
            encode_list(o, |o| self.transactions.iter().for_each(|t| t.rlp_append(o)));
            encode_list(o, |o| self.uncles.iter().for_each(|u| u.rlp_append(o)));
        });
    }
}

impl Decodable for Body {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let mut l = ListDecoder::new(buf)?;
        let transactions = quorum_rlp::decode_vec::<Transaction>(l.buf())?.into_iter().map(Arc::new).collect();
        let uncles = quorum_rlp::decode_vec::<Header>(l.buf())?;
        l.finish()?;
        Ok(Body { transactions, uncles })
    }
}
