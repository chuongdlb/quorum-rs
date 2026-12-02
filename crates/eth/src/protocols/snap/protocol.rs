//! Port of `eth/protocols/snap/protocol.go`: the `snap` wire protocol messages.

use quorum_common::Hash;
use quorum_rlp::{decode_vec, encode_slice, Decodable, Encodable, RlpDecodable, RlpEncodable};

/// A list of byte strings (Go `[][]byte`) usable as an element of a list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ByteList(pub Vec<Vec<u8>>);

impl Encodable for ByteList {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_slice(out, &self.0)
    }
}

impl Decodable for ByteList {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        Ok(ByteList(decode_vec::<Vec<u8>>(buf)?))
    }
}

/// A list of storage slots (Go `[]*StorageData`) usable as an element of a list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SlotList(pub Vec<StorageData>);

impl Encodable for SlotList {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_slice(out, &self.0)
    }
}

impl Decodable for SlotList {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        Ok(SlotList(decode_vec::<StorageData>(buf)?))
    }
}

/// Go `snap1`.
pub const SNAP1: u32 = 1;

/// Go `ProtocolName`: the official short name of the `snap` protocol used during devp2p
/// capability negotiation.
pub const PROTOCOL_NAME: &str = "snap";

/// Go `ProtocolVersions`: the supported versions of the `snap` protocol (first is primary).
pub const PROTOCOL_VERSIONS: [u32; 1] = [SNAP1];

/// Go `protocolLengths`: the number of implemented messages of a protocol version.
pub fn protocol_length(version: u32) -> u64 {
    match version {
        SNAP1 => 8,
        _ => 0,
    }
}

/// Go `maxMessageSize`: the maximum cap on the size of a protocol message.
pub const MAX_MESSAGE_SIZE: u32 = 10 * 1024 * 1024;

pub const GET_ACCOUNT_RANGE_MSG: u64 = 0x00;
pub const ACCOUNT_RANGE_MSG: u64 = 0x01;
pub const GET_STORAGE_RANGES_MSG: u64 = 0x02;
pub const STORAGE_RANGES_MSG: u64 = 0x03;
pub const GET_BYTE_CODES_MSG: u64 = 0x04;
pub const BYTE_CODES_MSG: u64 = 0x05;
pub const GET_TRIE_NODES_MSG: u64 = 0x06;
pub const TRIE_NODES_MSG: u64 = 0x07;

pub const ERR_MSG_TOO_LARGE: &str = "message too long";
pub const ERR_DECODE: &str = "invalid message";
pub const ERR_INVALID_MSG_CODE: &str = "invalid message code";
pub const ERR_BAD_REQUEST: &str = "bad request";

/// Go `GetAccountRangePacket`: an account query.
#[derive(Clone, Debug, Default, PartialEq, Eq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "snap.GetAccountRangePacket")]
pub struct GetAccountRangePacket {
    /// Request ID to match up responses with
    #[rlp(go_name = "ID")]
    pub id: u64,
    /// Root hash of the account trie to serve
    #[rlp(go_name = "Root")]
    pub root: Hash,
    /// Hash of the first account to retrieve
    #[rlp(go_name = "Origin")]
    pub origin: Hash,
    /// Hash of the last account to retrieve
    #[rlp(go_name = "Limit")]
    pub limit: Hash,
    /// Soft limit at which to stop returning data
    #[rlp(go_name = "Bytes")]
    pub bytes: u64,
}

/// Go `AccountData`: a single account in a query response (the body is the slim RLP).
#[derive(Clone, Debug, Default, PartialEq, Eq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "snap.AccountData")]
pub struct AccountData {
    /// Hash of the account
    #[rlp(go_name = "Hash")]
    pub hash: Hash,
    /// Account body in slim format
    #[rlp(go_name = "Body")]
    pub body: quorum_rlp::RawValue,
}

/// Go `AccountRangePacket`: an account query response.
#[derive(Clone, Debug, Default, PartialEq, Eq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "snap.AccountRangePacket")]
pub struct AccountRangePacket {
    /// ID of the request this is a response for
    #[rlp(go_name = "ID")]
    pub id: u64,
    /// List of consecutive accounts from the trie
    #[rlp(go_name = "Accounts")]
    pub accounts: Vec<AccountData>,
    /// List of trie nodes proving the account range
    #[rlp(go_name = "Proof")]
    pub proof: Vec<Vec<u8>>,
}

impl AccountRangePacket {
    /// Go `Unpack`: retrieves the accounts from the range packet and converts from slim wire
    /// representation to consensus format. The returned data is RLP encoded since it's
    /// expected to be serialized to disk without further interpretation.
    pub fn unpack(&self) -> Result<(Vec<Hash>, Vec<Vec<u8>>), String> {
        let mut hashes = Vec::with_capacity(self.accounts.len());
        let mut accounts = Vec::with_capacity(self.accounts.len());
        for acc in &self.accounts {
            let val = quorum_snapshot::full_account_rlp(&acc.body.0).map_err(|e| format!("invalid account {}: {e}", hex::encode(&acc.body.0)))?;
            hashes.push(acc.hash);
            accounts.push(val);
        }
        Ok((hashes, accounts))
    }
}

/// Go `GetStorageRangesPacket`: a storage slot query.
#[derive(Clone, Debug, Default, PartialEq, Eq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "snap.GetStorageRangesPacket")]
pub struct GetStorageRangesPacket {
    #[rlp(go_name = "ID")]
    pub id: u64,
    /// Root hash of the account trie to serve
    #[rlp(go_name = "Root")]
    pub root: Hash,
    /// Account hashes of the storage tries to serve
    #[rlp(go_name = "Accounts")]
    pub accounts: Vec<Hash>,
    /// Hash of the first storage slot to retrieve (large contract mode)
    #[rlp(go_name = "Origin")]
    pub origin: Vec<u8>,
    /// Hash of the last storage slot to retrieve (large contract mode)
    #[rlp(go_name = "Limit")]
    pub limit: Vec<u8>,
    #[rlp(go_name = "Bytes")]
    pub bytes: u64,
}

/// Go `StorageData`: a single storage slot in a query response.
#[derive(Clone, Debug, Default, PartialEq, Eq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "snap.StorageData")]
pub struct StorageData {
    #[rlp(go_name = "Hash")]
    pub hash: Hash,
    #[rlp(go_name = "Body")]
    pub body: Vec<u8>,
}

/// Go `StorageRangesPacket`: a storage slot query response.
#[derive(Clone, Debug, Default, PartialEq, Eq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "snap.StorageRangesPacket")]
pub struct StorageRangesPacket {
    #[rlp(go_name = "ID")]
    pub id: u64,
    /// Lists of consecutive storage slots for the requested accounts
    #[rlp(go_name = "Slots")]
    pub slots: Vec<SlotList>,
    /// Merkle proofs for the *last* slot range, if it's incomplete
    #[rlp(go_name = "Proof")]
    pub proof: Vec<Vec<u8>>,
}

impl StorageRangesPacket {
    /// Go `Unpack`: retrieves the storage slots from the range packet and returns them in a
    /// split flat format that's more consistent with the internal data structures.
    pub fn unpack(&self) -> (Vec<Vec<Hash>>, Vec<Vec<Vec<u8>>>) {
        let hashset = self.slots.iter().map(|s| s.0.iter().map(|x| x.hash).collect()).collect();
        let slotset = self.slots.iter().map(|s| s.0.iter().map(|x| x.body.clone()).collect()).collect();
        (hashset, slotset)
    }
}

/// Go `GetByteCodesPacket`: a contract bytecode query.
#[derive(Clone, Debug, Default, PartialEq, Eq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "snap.GetByteCodesPacket")]
pub struct GetByteCodesPacket {
    #[rlp(go_name = "ID")]
    pub id: u64,
    /// Code hashes to retrieve the code for
    #[rlp(go_name = "Hashes")]
    pub hashes: Vec<Hash>,
    #[rlp(go_name = "Bytes")]
    pub bytes: u64,
}

/// Go `ByteCodesPacket`: a contract bytecode query response.
#[derive(Clone, Debug, Default, PartialEq, Eq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "snap.ByteCodesPacket")]
pub struct ByteCodesPacket {
    #[rlp(go_name = "ID")]
    pub id: u64,
    /// Requested contract bytecodes
    #[rlp(go_name = "Codes")]
    pub codes: Vec<Vec<u8>>,
}

/// Go `TrieNodePathSet`: a list of trie node paths to retrieve. The first element is the path
/// in the account trie and the remaining elements are paths in the storage trie.
pub type TrieNodePathSet = ByteList;

/// Go `GetTrieNodesPacket`: a state trie node query.
#[derive(Clone, Debug, Default, PartialEq, Eq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "snap.GetTrieNodesPacket")]
pub struct GetTrieNodesPacket {
    #[rlp(go_name = "ID")]
    pub id: u64,
    #[rlp(go_name = "Root")]
    pub root: Hash,
    /// Trie node hashes to retrieve the nodes for
    #[rlp(go_name = "Paths")]
    pub paths: Vec<TrieNodePathSet>,
    #[rlp(go_name = "Bytes")]
    pub bytes: u64,
}

/// Go `TrieNodesPacket`: a state trie node query response.
#[derive(Clone, Debug, Default, PartialEq, Eq, RlpEncodable, RlpDecodable)]
#[rlp(go_name = "snap.TrieNodesPacket")]
pub struct TrieNodesPacket {
    #[rlp(go_name = "ID")]
    pub id: u64,
    /// Requested state trie nodes
    #[rlp(go_name = "Nodes")]
    pub nodes: Vec<Vec<u8>>,
}

/// The packets handed to `Backend::handle` (Go `Packet`).
#[derive(Clone, Debug)]
pub enum Packet {
    GetAccountRange(GetAccountRangePacket),
    AccountRange(AccountRangePacket),
    GetStorageRanges(GetStorageRangesPacket),
    StorageRanges(StorageRangesPacket),
    GetByteCodes(GetByteCodesPacket),
    ByteCodes(ByteCodesPacket),
    GetTrieNodes(GetTrieNodesPacket),
    TrieNodes(TrieNodesPacket),
}

impl Packet {
    /// Go `Name`.
    pub fn name(&self) -> &'static str {
        match self {
            Packet::GetAccountRange(_) => "GetAccountRange",
            Packet::AccountRange(_) => "AccountRange",
            Packet::GetStorageRanges(_) => "GetStorageRanges",
            Packet::StorageRanges(_) => "StorageRanges",
            Packet::GetByteCodes(_) => "GetByteCodes",
            Packet::ByteCodes(_) => "ByteCodes",
            Packet::GetTrieNodes(_) => "GetTrieNodes",
            Packet::TrieNodes(_) => "TrieNodes",
        }
    }

    /// Go `Kind`.
    pub fn kind(&self) -> u64 {
        match self {
            Packet::GetAccountRange(_) => GET_ACCOUNT_RANGE_MSG,
            Packet::AccountRange(_) => ACCOUNT_RANGE_MSG,
            Packet::GetStorageRanges(_) => GET_STORAGE_RANGES_MSG,
            Packet::StorageRanges(_) => STORAGE_RANGES_MSG,
            Packet::GetByteCodes(_) => GET_BYTE_CODES_MSG,
            Packet::ByteCodes(_) => BYTE_CODES_MSG,
            Packet::GetTrieNodes(_) => GET_TRIE_NODES_MSG,
            Packet::TrieNodes(_) => TRIE_NODES_MSG,
        }
    }
}
