//! Port of `private/engine/qlightptm`: the caching proxy used by QLight clients.

use crate::cache::{Cache, PrivateCacheItem};
use crate::engine::*;
use crate::{HasRpcClient, PrivateTransactionManager as Ptm, RpcClientCaller};
use quorum_common::{empty_encrypted_payload_hash, DecryptRequest, EncryptedPayloadHash};
use std::sync::{Arc, RwLock};

/// Go `CPItem`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CpItem {
    pub item: PrivateCacheItem,
    pub is_sender: bool,
    pub is_empty: bool,
}

/// Go `CachablePrivateTransactionData`.
#[derive(Clone, Debug, Default)]
pub struct CachablePrivateTransactionData {
    pub hash: EncryptedPayloadHash,
    pub quorum_private_tx_data: QuorumPayloadExtra,
}

pub struct CachingProxyTxManager {
    features: FeatureSet,
    cache: Cache<CpItem>,
    rpc_client: RwLock<Option<Arc<dyn RpcClientCaller>>>,
}

impl Default for CachingProxyTxManager {
    fn default() -> Self {
        CachingProxyTxManager::new()
    }
}

impl CachingProxyTxManager {
    /// Go `qlightptm.New`.
    pub fn new() -> CachingProxyTxManager {
        CachingProxyTxManager { features: FeatureSet::new(&[PRIVACY_ENHANCEMENTS]), cache: Cache::new_default(), rpc_client: RwLock::new(None) }
    }

    /// Go `SetRPCClientCaller`.
    pub fn set_rpc_client_caller(&self, client: Arc<dyn RpcClientCaller>) {
        *self.rpc_client.write().unwrap() = Some(client);
    }

    fn rpc(&self) -> Result<Arc<dyn RpcClientCaller>, PtmError> {
        self.rpc_client.read().unwrap().clone().ok_or_else(|| PtmError::new("rpc client not set"))
    }

    fn receive_impl(&self, hash: &EncryptedPayloadHash, is_raw: bool) -> Result<(String, Vec<String>, Option<Vec<u8>>, Option<ExtraMetadata>), PtmError> {
        if empty_encrypted_payload_hash(hash) {
            return Ok((String::new(), vec![], None, None));
        }
        let mut cache_key = hash.hex();
        if is_raw {
            cache_key = format!("{}-incomplete", cache_key);
        }
        log::info!("qlight: retrieving private data from ptm cache");
        if let Some(item) = self.cache.get(&cache_key) {
            if item.is_empty {
                return Ok((String::new(), vec![], None, None));
            }
            let payload = if item.item.payload.is_empty() { None } else { Some(item.item.payload.clone()) };
            return Ok((item.item.extra.sender.clone(), item.item.extra.managed_parties.clone(), payload, Some(item.item.extra)));
        }
        log::info!("qlight: no private data in ptm cache, retrieving from qlight server node");
        let result = self.rpc()?.call("eth_getQuorumPayloadExtra", vec![serde_json::Value::String(hash.hex())]).map_err(PtmError)?;
        let result = parse_quorum_payload_extra(&result).map_err(PtmError)?;
        if result.payload.len() > 3 {
            let payload_bytes = go_hex_decode(&result.payload[2..]).map_err(PtmError)?;
            let to_cache = CachablePrivateTransactionData { hash: *hash, quorum_private_tx_data: result.clone() };
            if let Err(e) = self.cache(&to_cache) {
                log::warn!("unable to cache ptm data err={}", e);
            }
            let extra = result.extra_meta_data.clone().unwrap_or_default();
            return Ok((extra.sender.clone(), extra.managed_parties.clone(), Some(payload_bytes), result.extra_meta_data));
        }
        Ok((String::new(), vec![], None, None))
    }

    /// Go `CheckAndAddEmptyToCache`.
    pub fn check_and_add_empty_to_cache(&self, hash: &EncryptedPayloadHash) {
        if empty_encrypted_payload_hash(hash) {
            return;
        }
        let cache_key = hash.hex();
        if self.cache.get(&cache_key).is_some() {
            return;
        }
        self.cache.set(&cache_key, CpItem { is_empty: true, ..Default::default() });
    }

    /// Go `Cache`.
    pub fn cache(&self, d: &CachablePrivateTransactionData) -> Result<(), String> {
        if empty_encrypted_payload_hash(&d.hash) {
            return Ok(());
        }
        let payload = quorum_common::hexutil::decode(&d.quorum_private_tx_data.payload).map_err(|e| e.to_string())?;
        self.cache.set(
            &d.hash.hex(),
            CpItem { item: PrivateCacheItem { payload, extra: d.quorum_private_tx_data.extra_meta_data.clone().unwrap_or_default() }, is_sender: d.quorum_private_tx_data.is_sender, is_empty: false },
        );
        Ok(())
    }
}

/// Go `hex.DecodeString`.
fn go_hex_decode(s: &str) -> Result<Vec<u8>, String> {
    if s.len() % 2 == 1 {
        // Go reports the first invalid byte before the odd length when there is one
        if let Some(c) = s.chars().find(|c| !c.is_ascii_hexdigit()) {
            return Err(format!("encoding/hex: invalid byte: U+{:04X} '{}'", c as u32, c));
        }
        return Err("encoding/hex: odd length hex string".into());
    }
    hex::decode(s).map_err(|e| match e {
        hex::FromHexError::InvalidHexCharacter { c, .. } => format!("encoding/hex: invalid byte: U+{:04X} '{}'", c as u32, c),
        other => other.to_string(),
    })
}

fn parse_quorum_payload_extra(v: &serde_json::Value) -> Result<QuorumPayloadExtra, String> {
    use crate::json::get_field;
    let o = match v {
        serde_json::Value::Object(o) => o,
        serde_json::Value::Null => return Ok(QuorumPayloadExtra::default()),
        _ => return Err("json: cannot unmarshal into Go value of type engine.QuorumPayloadExtra".into()),
    };
    let payload = match get_field(o, "Payload") {
        Some(serde_json::Value::String(s)) => s.clone(),
        _ => String::new(),
    };
    let is_sender = matches!(get_field(o, "IsSender"), Some(serde_json::Value::Bool(true)));
    let extra = match get_field(o, "ExtraMetaData") {
        Some(serde_json::Value::Object(e)) => {
            let strs = |n: &str| -> Vec<String> {
                match get_field(e, n) {
                    Some(serde_json::Value::Array(a)) => a.iter().filter_map(|x| x.as_str().map(String::from)).collect(),
                    _ => vec![],
                }
            };
            let ac_hashes = quorum_common::EncryptedPayloadHashes::from_base64s(&strs("ACHashes")).map_err(|e| e.to_string())?;
            let root = match get_field(e, "ACMerkleRoot") {
                Some(serde_json::Value::String(s)) => s.parse::<quorum_common::Hash>().map_err(|e| e.to_string())?,
                _ => Default::default(),
            };
            Some(ExtraMetadata {
                ac_hashes,
                ac_merkle_root: root,
                privacy_flag: PrivacyFlagType(get_field(e, "PrivacyFlag").and_then(|x| x.as_u64()).unwrap_or(0)),
                managed_parties: strs("ManagedParties"),
                sender: match get_field(e, "Sender") {
                    Some(serde_json::Value::String(s)) => s.clone(),
                    _ => String::new(),
                },
                mandatory_recipients: strs("MandatoryRecipients"),
            })
        }
        _ => None,
    };
    Ok(QuorumPayloadExtra { payload, extra_meta_data: extra, is_sender })
}

impl HasRpcClient for CachingProxyTxManager {
    fn set_rpc_client(&self, client: Arc<dyn RpcClientCaller>) {
        self.set_rpc_client_caller(client);
    }
}

impl Ptm for CachingProxyTxManager {
    fn send(&self, _: &[u8], _: &str, _: &[String], _: &ExtraMetadata) -> Result<(String, Vec<String>, EncryptedPayloadHash), PtmError> {
        panic!("implement me")
    }

    fn encrypt_payload(&self, _: &[u8], _: &str, _: &[String], _: &ExtraMetadata) -> Result<Vec<u8>, PtmError> {
        panic!("implement me")
    }

    fn store_raw(&self, _: &[u8], _: &str) -> Result<EncryptedPayloadHash, PtmError> {
        panic!("implement me")
    }

    fn send_signed_tx(&self, _: &EncryptedPayloadHash, _: &[String], _: &ExtraMetadata) -> Result<(String, Vec<String>, Vec<u8>), PtmError> {
        panic!("implement me")
    }

    fn receive(&self, hash: &EncryptedPayloadHash) -> Result<(String, Vec<String>, Option<Vec<u8>>, Option<ExtraMetadata>), PtmError> {
        self.receive_impl(hash, false)
    }

    fn receive_raw(&self, hash: &EncryptedPayloadHash) -> Result<(Option<Vec<u8>>, String, Option<ExtraMetadata>), PtmError> {
        let (sender, _, data, extra) = self.receive_impl(hash, true)?;
        Ok((data, sender, extra))
    }

    fn decrypt_payload(&self, payload: &DecryptRequest) -> Result<(Vec<u8>, ExtraMetadata), PtmError> {
        let payload_hex = format!("0x{}", hex::encode(crate::json::decrypt_request_json(payload).as_bytes()));
        let result = self.rpc()?.call("eth_decryptQuorumPayload", vec![serde_json::Value::String(payload_hex)]).map_err(PtmError)?;
        let result = parse_quorum_payload_extra(&result).map_err(PtmError)?;
        let mut response_payload_hex = result.payload.as_str();
        if response_payload_hex.len() < 3 {
            return Err(PtmError::new("Invalid payload hex"));
        }
        if &response_payload_hex[..2] == "0x" {
            response_payload_hex = &response_payload_hex[2..];
        }
        let response_payload = go_hex_decode(response_payload_hex).map_err(PtmError)?;
        Ok((response_payload, result.extra_meta_data.unwrap_or_default()))
    }

    fn is_sender(&self, data: &EncryptedPayloadHash) -> Result<bool, PtmError> {
        self.receive_impl(data, false)?;
        if let Some(item) = self.cache.get(&data.hex()) {
            return Ok(item.is_sender);
        }
        Ok(false)
    }

    fn get_participants(&self, _: &EncryptedPayloadHash) -> Result<Vec<String>, PtmError> {
        panic!("implement me")
    }

    fn get_mandatory(&self, _: &EncryptedPayloadHash) -> Result<Vec<String>, PtmError> {
        panic!("implement me")
    }

    fn groups(&self) -> Result<Vec<PrivacyGroup>, PtmError> {
        panic!("implement me")
    }

    fn name(&self) -> String {
        "CachingP2PProxy".into()
    }

    fn has_feature(&self, f: Feature) -> bool {
        self.features.has_feature(f)
    }

    fn is_qlight(&self) -> bool {
        true
    }

    fn as_has_rpc_client(&self) -> Option<&dyn HasRpcClient> {
        Some(self)
    }
}
