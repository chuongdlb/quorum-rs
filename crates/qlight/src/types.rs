//! Port of `qlight/types.go`: the private block data that a qlight server sends to its clients
//! and the interfaces of the qlight services.

use quorum_common::{EncryptedPayloadHash, EncryptedPayloadHashes, Hash};
use quorum_private::engine::{ExtraMetadata, QuorumPayloadExtra};
use quorum_private::qlightptm::CachablePrivateTransactionData;
use quorum_rlp::{Decodable, Encodable, RlpDecodable, RlpEncodable};
use quorum_types::{Block, PrivacyFlagType, PrivateStateIdentifier};
use std::sync::Arc;

pub use quorum_core::blockchain::PrivateStateRootHashValidator;

/// Go `PrivateClientCache`.
pub trait PrivateClientCache: PrivateStateRootHashValidator {
    /// Go `AddPrivateBlock`.
    fn add_private_block(&self, block_private_data: &BlockPrivateData) -> Result<(), String>;
    /// Go `CheckAndAddEmptyEntry`.
    fn check_and_add_empty_entry(&self, hash: &EncryptedPayloadHash);
}

/// Go `PrivateBlockDataResolver`.
pub trait PrivateBlockDataResolver: Send + Sync {
    /// Go `PrepareBlockPrivateData`: the private data of the block for a PSI (`None` when the
    /// block has no private transaction visible to it).
    fn prepare_block_private_data(&self, block: &Block, psi: &str) -> Result<Option<BlockPrivateData>, String>;
}

/// Go `AuthProvider`.
#[async_trait::async_trait]
pub trait AuthProvider: Send + Sync {
    /// Go `Initialize`.
    async fn initialize(&self) -> Result<(), String>;
    /// Go `Authorize`.
    async fn authorize(&self, token: &str, psi: &str) -> Result<(), String>;
}

/// Go `CacheWithEmpty`: the transaction cache of the qlight client (`qlightptm`).
pub trait CacheWithEmpty: Send + Sync {
    fn cache(&self, d: &CachablePrivateTransactionData) -> Result<(), String>;
    fn check_and_add_empty_to_cache(&self, hash: &EncryptedPayloadHash);
}

impl CacheWithEmpty for quorum_private::qlightptm::CachingProxyTxManager {
    fn cache(&self, d: &CachablePrivateTransactionData) -> Result<(), String> {
        quorum_private::qlightptm::CachingProxyTxManager::cache(self, d)
    }
    fn check_and_add_empty_to_cache(&self, hash: &EncryptedPayloadHash) {
        quorum_private::qlightptm::CachingProxyTxManager::check_and_add_empty_to_cache(self, hash)
    }
}

/// Go `AuthManagerProvider`: yields the node's authentication manager, if any.
pub type AuthManagerProvider = Arc<dyn Fn() -> Option<Arc<dyn quorum_rpc::security::AuthenticationManager>> + Send + Sync>;

/// Go `BlockPrivateData`: the private data of one block for one private state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlockPrivateData {
    pub block_hash: Hash,
    pub psi: PrivateStateIdentifier,
    pub private_state_root: Hash,
    pub private_transactions: Vec<PrivateTransactionData>,
}

/// Go `QLightCacheKey`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QLightCacheKey {
    pub block_hash: Hash,
    pub psi: PrivateStateIdentifier,
}

impl QLightCacheKey {
    /// Go `QLightCacheKey.String`: the base64 of the RLP of the key (the error text if it
    /// cannot be encoded).
    pub fn key_string(&self) -> String {
        use base64::Engine;
        #[derive(RlpEncodable)]
        struct Key {
            block_hash: Hash,
            psi: String,
        }
        let w = Key { block_hash: self.block_hash, psi: self.psi.0.clone() };
        base64::engine::general_purpose::STANDARD.encode(quorum_rlp::encode(&w))
    }
}

/// Go `PrivateTransactionData`: one private transaction of a block. In Go `Hash` and `Extra` are
/// pointers; the resolver always sets them, a nil one would be written as an empty value (and
/// is rejected by the decoder, as in Go).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrivateTransactionData {
    pub hash: Option<EncryptedPayloadHash>,
    pub payload: Vec<u8>,
    pub extra: Option<ExtraMetadata>,
    pub is_sender: bool,
}

impl PrivateTransactionData {
    /// Go `ToCachable`. (The Go method dereferences `Hash`; a missing hash is the zero one.)
    pub fn to_cachable(&self) -> CachablePrivateTransactionData {
        CachablePrivateTransactionData {
            hash: self.hash.unwrap_or_default(),
            quorum_private_tx_data: QuorumPayloadExtra { payload: format!("0x{}", hex::encode(&self.payload)), extra_meta_data: self.extra.clone(), is_sender: self.is_sender },
        }
    }
}

// ---- the wire encoding (Go's reflection encoder over the structs above) ----------------------

#[derive(RlpEncodable, RlpDecodable)]
#[rlp(go_name = "engine.ExtraMetadata")]
struct ExtraWire {
    #[rlp(go_name = "ACHashes")]
    ac_hashes: EncryptedPayloadHashes,
    #[rlp(go_name = "ACMerkleRoot")]
    ac_merkle_root: Hash,
    #[rlp(go_name = "PrivacyFlag")]
    privacy_flag: u64,
    #[rlp(go_name = "ManagedParties")]
    managed_parties: Vec<String>,
    #[rlp(go_name = "Sender")]
    sender: String,
    #[rlp(go_name = "MandatoryRecipients")]
    mandatory_recipients: Vec<String>,
}

impl From<&ExtraMetadata> for ExtraWire {
    fn from(e: &ExtraMetadata) -> ExtraWire {
        ExtraWire {
            ac_hashes: e.ac_hashes.clone(),
            ac_merkle_root: e.ac_merkle_root,
            privacy_flag: e.privacy_flag.0,
            managed_parties: e.managed_parties.clone(),
            sender: e.sender.clone(),
            mandatory_recipients: e.mandatory_recipients.clone(),
        }
    }
}

impl From<ExtraWire> for ExtraMetadata {
    fn from(e: ExtraWire) -> ExtraMetadata {
        ExtraMetadata {
            ac_hashes: e.ac_hashes,
            ac_merkle_root: e.ac_merkle_root,
            privacy_flag: PrivacyFlagType(e.privacy_flag),
            managed_parties: e.managed_parties,
            sender: e.sender,
            mandatory_recipients: e.mandatory_recipients,
        }
    }
}

#[derive(RlpEncodable, RlpDecodable)]
#[rlp(go_name = "qlight.PrivateTransactionData")]
struct PtdWire {
    #[rlp(go_name = "Hash")]
    hash: Option<EncryptedPayloadHash>,
    #[rlp(go_name = "Payload")]
    payload: Vec<u8>,
    #[rlp(go_name = "Extra")]
    extra: Option<ExtraWire>,
    #[rlp(go_name = "IsSender")]
    is_sender: bool,
}

#[derive(RlpEncodable, RlpDecodable)]
#[rlp(go_name = "qlight.BlockPrivateData")]
struct BpdWire {
    #[rlp(go_name = "BlockHash")]
    block_hash: Hash,
    #[rlp(go_name = "PSI")]
    psi: String,
    #[rlp(go_name = "PrivateStateRoot")]
    private_state_root: Hash,
    #[rlp(go_name = "PrivateTransactions")]
    private_transactions: Vec<PtdWire>,
}

impl From<&PrivateTransactionData> for PtdWire {
    fn from(p: &PrivateTransactionData) -> PtdWire {
        PtdWire { hash: p.hash, payload: p.payload.clone(), extra: p.extra.as_ref().map(ExtraWire::from), is_sender: p.is_sender }
    }
}

impl From<PtdWire> for PrivateTransactionData {
    fn from(p: PtdWire) -> PrivateTransactionData {
        PrivateTransactionData { hash: p.hash, payload: p.payload, extra: p.extra.map(ExtraMetadata::from), is_sender: p.is_sender }
    }
}

impl Encodable for BlockPrivateData {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        BpdWire {
            block_hash: self.block_hash,
            psi: self.psi.0.clone(),
            private_state_root: self.private_state_root,
            private_transactions: self.private_transactions.iter().map(PtdWire::from).collect(),
        }
        .rlp_append(out)
    }
}

impl Decodable for BlockPrivateData {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let w = BpdWire::rlp_decode(buf)?;
        Ok(BlockPrivateData {
            block_hash: w.block_hash,
            psi: PrivateStateIdentifier(w.psi),
            private_state_root: w.private_state_root,
            private_transactions: w.private_transactions.into_iter().map(PrivateTransactionData::from).collect(),
        })
    }
    fn rlp_type_name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("qlight.BlockPrivateData")
    }
}

impl Encodable for PrivateTransactionData {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        PtdWire::from(self).rlp_append(out)
    }
}

impl Decodable for PrivateTransactionData {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        PtdWire::rlp_decode(buf).map(PrivateTransactionData::from)
    }
    fn rlp_type_name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("qlight.PrivateTransactionData")
    }
}
