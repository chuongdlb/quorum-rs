//! Port of `eth/protocols/eth/protocol.go`: protocol versions, message codes and the packets
//! that travel on the wire.

use quorum_common::{Hash, U256};
use quorum_core::forkid;
use quorum_rlp::{decode_vec, encode_list, encode_slice, Decodable, Encodable, ListDecoder, RlpDecodable, RlpEncodable};
use quorum_types::{Block, Body, Header, Receipt, Transaction};
use std::fmt;
use std::sync::Arc;

pub const ETH65: u32 = 65;
pub const ETH66: u32 = 66;

/// The official short name of the `eth` protocol used during devp2p capability negotiation.
pub const PROTOCOL_NAME: &str = "eth";

/// The supported versions of the `eth` protocol (first is primary).
pub const PROTOCOL_VERSIONS: [u32; 2] = [ETH66, ETH65];

/// The number of implemented messages for a protocol version.
pub fn protocol_length(version: u32) -> u64 {
    match version {
        ETH66 | ETH65 => 17,
        _ => 0,
    }
}

/// The maximum cap on the size of a protocol message.
pub const MAX_MESSAGE_SIZE: u32 = 10 * 1024 * 1024;

pub const STATUS_MSG: u64 = 0x00;
pub const NEW_BLOCK_HASHES_MSG: u64 = 0x01;
pub const TRANSACTIONS_MSG: u64 = 0x02;
pub const GET_BLOCK_HEADERS_MSG: u64 = 0x03;
pub const BLOCK_HEADERS_MSG: u64 = 0x04;
pub const GET_BLOCK_BODIES_MSG: u64 = 0x05;
pub const BLOCK_BODIES_MSG: u64 = 0x06;
pub const NEW_BLOCK_MSG: u64 = 0x07;
pub const GET_NODE_DATA_MSG: u64 = 0x0d;
pub const NODE_DATA_MSG: u64 = 0x0e;
pub const GET_RECEIPTS_MSG: u64 = 0x0f;
pub const RECEIPTS_MSG: u64 = 0x10;

// Protocol messages overloaded in eth/65
pub const NEW_POOLED_TRANSACTION_HASHES_MSG: u64 = 0x08;
pub const GET_POOLED_TRANSACTIONS_MSG: u64 = 0x09;
pub const POOLED_TRANSACTIONS_MSG: u64 = 0x0a;

/// The protocol errors of Go's `var (errNoStatusMsg ...)`; the texts are Go's.
pub const ERR_NO_STATUS_MSG: &str = "no status message";
pub const ERR_MSG_TOO_LARGE: &str = "message too long";
pub const ERR_DECODE: &str = "invalid message";
pub const ERR_INVALID_MSG_CODE: &str = "invalid message code";
pub const ERR_PROTOCOL_VERSION_MISMATCH: &str = "protocol version mismatch";
pub const ERR_NETWORK_ID_MISMATCH: &str = "network ID mismatch";
pub const ERR_GENESIS_MISMATCH: &str = "genesis mismatch";
pub const ERR_FORK_ID_REJECTED: &str = "fork ID rejected";

/// A `forkid.ID` with its RLP decoding (the encoding lives in `quorum-core`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ForkId(pub forkid::ID);

impl Encodable for ForkId {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        self.0.rlp_append(out)
    }
}

impl Decodable for ForkId {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let mut l = ListDecoder::new(buf)?;
        let hash: [u8; 4] = l.next()?;
        let next: u64 = l.next()?;
        l.finish()?;
        Ok(ForkId(forkid::ID { hash, next }))
    }

    fn rlp_type_name() -> std::borrow::Cow<'static, str> {
        "forkid.ID".into()
    }
}

/// Go `StatusPacket`: the network packet for the status message for eth/64 and later.
#[derive(Clone, Debug, Default, PartialEq, Eq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "eth.StatusPacket")]
pub struct StatusPacket {
    #[rlp(go_name = "ProtocolVersion")]
    pub protocol_version: u32,
    #[rlp(go_name = "NetworkID")]
    pub network_id: u64,
    #[rlp(go_name = "TD")]
    pub td: U256,
    #[rlp(go_name = "Head")]
    pub head: Hash,
    #[rlp(go_name = "Genesis")]
    pub genesis: Hash,
    #[rlp(go_name = "ForkID")]
    pub fork_id: ForkId,
}

/// One announced block of a [`NewBlockHashesPacket`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, RlpEncodable, RlpDecodable)]
pub struct NewBlockHash {
    /// Hash of one particular block being announced
    pub hash: Hash,
    /// Number of one particular block being announced
    pub number: u64,
}

macro_rules! list_packet {
    ($(#[$m:meta])* $name:ident, $elem:ty) => {
        $(#[$m])*
        #[derive(Clone, Debug, Default, PartialEq)]
        pub struct $name(pub Vec<$elem>);

        impl Encodable for $name {
            fn rlp_append(&self, out: &mut Vec<u8>) {
                encode_slice(out, &self.0)
            }
        }

        impl Decodable for $name {
            fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
                Ok($name(decode_vec::<$elem>(buf)?))
            }
        }
    };
}

list_packet!(
    /// Go `NewBlockHashesPacket`: the network packet for the block announcements.
    NewBlockHashesPacket,
    NewBlockHash
);

impl NewBlockHashesPacket {
    /// Go `Unpack`: the block hashes and numbers in a split flat format.
    pub fn unpack(&self) -> (Vec<Hash>, Vec<u64>) {
        (self.0.iter().map(|b| b.hash).collect(), self.0.iter().map(|b| b.number).collect())
    }
}

/// Go `TransactionsPacket`: the network packet for broadcasting new transactions.
#[derive(Clone, Debug, Default)]
pub struct TransactionsPacket(pub Vec<Arc<Transaction>>);

impl Encodable for TransactionsPacket {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_list(out, |o| self.0.iter().for_each(|t| t.rlp_append(o)))
    }
}

impl Decodable for TransactionsPacket {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        Ok(TransactionsPacket(decode_vec::<Transaction>(buf)?.into_iter().map(Arc::new).collect()))
    }
}

/// Go `HashOrNumber`: a combined field for specifying an origin block. Exactly one of the two
/// is meaningful: the hash when it is non-zero, the number otherwise.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HashOrNumber {
    /// Block hash from which to retrieve headers (excludes Number)
    pub hash: Hash,
    /// Block number from which to retrieve headers (excludes Hash)
    pub number: u64,
}

impl HashOrNumber {
    /// Go `EncodeRLP`: fails when both fields are set.
    pub fn check(&self) -> Result<(), String> {
        if self.hash != Hash::default() && self.number != 0 {
            return Err(format!("both origin hash ({}) and number ({}) provided", hex::encode(self.hash.0), self.number));
        }
        Ok(())
    }
}

impl Encodable for HashOrNumber {
    /// Go `EncodeRLP`. Both fields set is an error in Go; callers use [`HashOrNumber::check`]
    /// before encoding (the hash wins here).
    fn rlp_append(&self, out: &mut Vec<u8>) {
        if self.hash == Hash::default() {
            self.number.rlp_append(out)
        } else {
            self.hash.rlp_append(out)
        }
    }
}

impl Decodable for HashOrNumber {
    /// Go `DecodeRLP`: a 32 byte string is a hash, a string of up to 8 bytes a number.
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let (kind, content, _) = quorum_rlp::split(buf)?;
        let size = content.len();
        let _ = kind;
        let mut hn = HashOrNumber::default();
        if size == 32 {
            hn.hash = Hash::rlp_decode(buf)?;
        } else if size <= 8 {
            hn.number = u64::rlp_decode(buf)?;
        } else {
            return Err(quorum_rlp::Error::Custom(format!("invalid input size {size} for origin")));
        }
        Ok(hn)
    }
}

/// Go `GetBlockHeadersPacket`: a block header query.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "eth.GetBlockHeadersPacket")]
pub struct GetBlockHeadersPacket {
    /// Block from which to retrieve headers
    #[rlp(go_name = "Origin")]
    pub origin: HashOrNumber,
    /// Maximum number of headers to retrieve
    #[rlp(go_name = "Amount")]
    pub amount: u64,
    /// Blocks to skip between consecutive headers
    #[rlp(go_name = "Skip")]
    pub skip: u64,
    /// Query direction (false = rising towards latest, true = falling towards genesis)
    #[rlp(go_name = "Reverse")]
    pub reverse: bool,
}

list_packet!(
    /// Go `BlockHeadersPacket`: a block header response.
    BlockHeadersPacket,
    Header
);

/// Go `NewBlockPacket`: the network packet for the block propagation message.
#[derive(Clone, Debug)]
pub struct NewBlockPacket {
    pub block: Block,
    pub td: U256,
}

impl Encodable for NewBlockPacket {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_list(out, |o| {
            self.block.rlp_append(o);
            self.td.rlp_append(o);
        })
    }
}

impl Decodable for NewBlockPacket {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let mut l = ListDecoder::new(buf)?;
        let block = Block::rlp_decode(l.buf())?;
        let td = U256::rlp_decode(l.buf())?;
        l.finish()?;
        Ok(NewBlockPacket { block, td })
    }
}

impl NewBlockPacket {
    /// Go `sanityCheck`: verifies that the values are reasonable, as a DoS protection.
    pub fn sanity_check(&self) -> Result<(), String> {
        self.block.sanity_check().map_err(|e| e.to_string())?;
        // TD at mainnet block #7753254 is 76 bits. If it becomes 100 million times
        // larger, it will still fit within 100 bits
        let tdlen = self.td.bit_len();
        if tdlen > 100 {
            return Err(format!("too large block TD: bitlen {tdlen}"));
        }
        Ok(())
    }
}

list_packet!(
    /// Go `GetBlockBodiesPacket`: a block body query.
    GetBlockBodiesPacket,
    Hash
);

/// Go `BlockBodiesPacket`: the network packet for block content distribution.
#[derive(Clone, Debug, Default)]
pub struct BlockBodiesPacket(pub Vec<Body>);

impl Encodable for BlockBodiesPacket {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_slice(out, &self.0)
    }
}

impl Decodable for BlockBodiesPacket {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        Ok(BlockBodiesPacket(decode_vec::<Body>(buf)?))
    }
}

impl BlockBodiesPacket {
    /// Go `Unpack`: the transactions and uncles in a split flat format.
    pub fn unpack(self) -> (Vec<Vec<Arc<Transaction>>>, Vec<Vec<Header>>) {
        let mut txs = Vec::with_capacity(self.0.len());
        let mut uncles = Vec::with_capacity(self.0.len());
        for b in self.0 {
            txs.push(b.transactions);
            uncles.push(b.uncles);
        }
        (txs, uncles)
    }
}

/// A list of already RLP encoded values (Go `[]rlp.RawValue`), sent verbatim.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RawList(pub Vec<Vec<u8>>);

impl Encodable for RawList {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_list(out, |o| self.0.iter().for_each(|r| o.extend_from_slice(r)))
    }
}

impl Decodable for RawList {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let raws = decode_vec::<quorum_rlp::RawValue>(buf)?;
        Ok(RawList(raws.into_iter().map(|r| r.0).collect()))
    }
}

list_packet!(
    /// Go `GetNodeDataPacket`: a trie node data query.
    GetNodeDataPacket,
    Hash
);

list_packet!(
    /// Go `NodeDataPacket`: the network packet for trie node data distribution.
    NodeDataPacket,
    Vec<u8>
);

list_packet!(
    /// Go `GetReceiptsPacket`: a block receipts query.
    GetReceiptsPacket,
    Hash
);

/// Go `ReceiptsPacket`: the network packet for block receipts distribution.
#[derive(Clone, Debug, Default)]
pub struct ReceiptsPacket(pub Vec<Vec<Receipt>>);

impl Encodable for ReceiptsPacket {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_list(out, |o| {
            for block in &self.0 {
                encode_slice(o, block)
            }
        })
    }
}

impl Decodable for ReceiptsPacket {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let mut l = ListDecoder::new(buf)?;
        let mut out = Vec::new();
        while !l.is_empty() {
            out.push(decode_vec::<Receipt>(l.buf())?);
        }
        Ok(ReceiptsPacket(out))
    }
}

list_packet!(
    /// Go `NewPooledTransactionHashesPacket`: a transaction announcement packet.
    NewPooledTransactionHashesPacket,
    Hash
);

list_packet!(
    /// Go `GetPooledTransactionsPacket`: a transaction query.
    GetPooledTransactionsPacket,
    Hash
);

/// Go `PooledTransactionsPacket`: the network packet for transaction distribution.
pub type PooledTransactionsPacket = TransactionsPacket;

/// The eth/66 form of a packet: the request id wrapping the eth/65 packet (Go `...Packet66`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Packet66<T> {
    pub request_id: u64,
    pub packet: T,
}

impl<T: Encodable> Encodable for Packet66<T> {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_list(out, |o| {
            self.request_id.rlp_append(o);
            self.packet.rlp_append(o);
        })
    }
}

impl<T: Decodable> Decodable for Packet66<T> {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let mut l = ListDecoder::new(buf)?;
        let request_id = u64::rlp_decode(l.buf())?;
        let packet = T::rlp_decode(l.buf())?;
        l.finish()?;
        Ok(Packet66 { request_id, packet })
    }
}

/// The unwrapped packets handed to `Backend::handle` (Go passes `Packet` values and the
/// backend switches on the dynamic type).
#[derive(Clone, Debug)]
pub enum Packet {
    Status(StatusPacket),
    NewBlockHashes(NewBlockHashesPacket),
    Transactions(TransactionsPacket),
    GetBlockHeaders(GetBlockHeadersPacket),
    BlockHeaders(BlockHeadersPacket),
    GetBlockBodies(GetBlockBodiesPacket),
    BlockBodies(BlockBodiesPacket),
    NewBlock(Arc<NewBlockPacket>),
    GetNodeData(GetNodeDataPacket),
    NodeData(NodeDataPacket),
    GetReceipts(GetReceiptsPacket),
    Receipts(ReceiptsPacket),
    NewPooledTransactionHashes(NewPooledTransactionHashesPacket),
    GetPooledTransactions(GetPooledTransactionsPacket),
    PooledTransactions(PooledTransactionsPacket),
}

impl Packet {
    /// Go `Name`: a string corresponding to the message type.
    pub fn name(&self) -> &'static str {
        match self {
            Packet::Status(_) => "Status",
            Packet::NewBlockHashes(_) => "NewBlockHashes",
            Packet::Transactions(_) => "Transactions",
            Packet::GetBlockHeaders(_) => "GetBlockHeaders",
            Packet::BlockHeaders(_) => "BlockHeaders",
            Packet::GetBlockBodies(_) => "GetBlockBodies",
            Packet::BlockBodies(_) => "BlockBodies",
            Packet::NewBlock(_) => "NewBlock",
            Packet::GetNodeData(_) => "GetNodeData",
            Packet::NodeData(_) => "NodeData",
            Packet::GetReceipts(_) => "GetReceipts",
            Packet::Receipts(_) => "Receipts",
            Packet::NewPooledTransactionHashes(_) => "NewPooledTransactionHashes",
            Packet::GetPooledTransactions(_) => "GetPooledTransactions",
            Packet::PooledTransactions(_) => "PooledTransactions",
        }
    }

    /// Go `Kind`: the message code.
    pub fn kind(&self) -> u64 {
        match self {
            Packet::Status(_) => STATUS_MSG,
            Packet::NewBlockHashes(_) => NEW_BLOCK_HASHES_MSG,
            Packet::Transactions(_) => TRANSACTIONS_MSG,
            Packet::GetBlockHeaders(_) => GET_BLOCK_HEADERS_MSG,
            Packet::BlockHeaders(_) => BLOCK_HEADERS_MSG,
            Packet::GetBlockBodies(_) => GET_BLOCK_BODIES_MSG,
            Packet::BlockBodies(_) => BLOCK_BODIES_MSG,
            Packet::NewBlock(_) => NEW_BLOCK_MSG,
            Packet::GetNodeData(_) => GET_NODE_DATA_MSG,
            Packet::NodeData(_) => NODE_DATA_MSG,
            Packet::GetReceipts(_) => GET_RECEIPTS_MSG,
            Packet::Receipts(_) => RECEIPTS_MSG,
            Packet::NewPooledTransactionHashes(_) => NEW_POOLED_TRANSACTION_HASHES_MSG,
            Packet::GetPooledTransactions(_) => GET_POOLED_TRANSACTIONS_MSG,
            Packet::PooledTransactions(_) => POOLED_TRANSACTIONS_MSG,
        }
    }
}

impl fmt::Display for Packet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Go `header.Number.Uint64()`.
pub fn header_number(h: &Header) -> u64 {
    h.number.as_limbs()[0]
}
