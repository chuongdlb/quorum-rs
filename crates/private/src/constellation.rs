//! Port of `private/engine/constellation`.

use crate::cache::Cache;
use crate::engine::*;
use crate::http::{Client, Request};
use crate::PrivateTransactionManager as Ptm;
use quorum_common::{base64, bytes_to_encrypted_payload_hash, empty_encrypted_payload_hash, DecryptRequest, EncryptedPayloadHash, EncryptedPayloadHashes, Hash};

/// The constellation cache item: Go caches a nil payload for "not found", so the payload is optional.
#[derive(Clone, Debug)]
struct Item {
    payload: Option<Vec<u8>>,
    extra: ExtraMetadata,
}

pub struct Constellation {
    node: Client,
    c: Cache<Item>,
}

/// Go `constellation.New`.
pub fn new(client: Client) -> Constellation {
    Constellation { node: client, c: Cache::new_default() }
}

fn non_200(res: &crate::http::Response) -> String {
    format!("Non-200 status code: {}", res.go_plus_v())
}

impl Constellation {
    /// Go `Client.SendPayload`.
    fn send_payload(&self, pl: &[u8], b64_from: &str, b64_to: &[String]) -> Result<EncryptedPayloadHash, String> {
        let (method, url) = ("POST", "http+unix://c/sendraw");
        let mut headers = Vec::new();
        if !b64_from.is_empty() {
            headers.push(("c11n-from".to_string(), b64_from.to_string()));
        }
        headers.push(("c11n-to".into(), b64_to.join(",")));
        headers.push(("Content-Type".into(), "application/octet-stream".into()));
        let res = self.node.do_request(&Request { method: method.into(), url: url.into(), headers, body: pl.to_vec() }).map_err(|e| format!("unable to submit request (method:{},path:{}). Cause: {}", method, url, e))?;
        if res.status != 200 {
            return Err(non_200(&res));
        }
        // base64.NewDecoder skips newline characters
        let compact: Vec<u8> = res.body.iter().copied().filter(|b| *b != b'\r' && *b != b'\n').collect();
        let hash_bytes = base64::decode_std(&compact).map_err(|e| format!("unable to decode response body for (method:{},path:{}). Cause: {}", method, url, e))?;
        Ok(bytes_to_encrypted_payload_hash(&hash_bytes))
    }

    /// Go `Client.ReceivePayload`.
    fn receive_payload(&self, key: &EncryptedPayloadHash) -> Result<(Option<Vec<u8>>, EncryptedPayloadHashes, Hash), String> {
        let (method, url) = ("GET", "http+unix://c/receiveraw");
        let res = self
            .node
            .do_request(&Request { method: method.into(), url: url.into(), headers: vec![("c11n-key".into(), key.to_base64())], body: vec![] })
            .map_err(|e| format!("unable to submit request (method:{},url:{}). Cause: {}", method, url, e))?;
        if res.status == 404 {
            // payload not found
            return Ok((None, EncryptedPayloadHashes::new(), Hash::default())); // empty payload
        }
        if res.status != 200 {
            return Err(non_200(&res));
        }
        Ok((Some(res.body), EncryptedPayloadHashes::new(), Hash::default()))
    }
}

impl Ptm for Constellation {
    fn send(&self, data: &[u8], from: &str, to: &[String], extra: &ExtraMetadata) -> Result<(String, Vec<String>, EncryptedPayloadHash), PtmError> {
        if extra.privacy_flag.is_not_standard_private() {
            return Err(err_private_tx_manager_does_not_support_privacy_enhancements());
        }
        let out = self.send_payload(data, from, to).map_err(PtmError)?;
        let cache_key = String::from_utf8_lossy(out.bytes()).into_owned();
        self.c.set(&cache_key, Item { payload: Some(data.to_vec()), extra: extra.clone() });
        Ok((String::new(), vec![], out))
    }

    fn encrypt_payload(&self, _: &[u8], _: &str, _: &[String], _: &ExtraMetadata) -> Result<Vec<u8>, PtmError> {
        Err(err_private_tx_manager_not_supported())
    }

    fn decrypt_payload(&self, _: &DecryptRequest) -> Result<(Vec<u8>, ExtraMetadata), PtmError> {
        Err(err_private_tx_manager_not_supported())
    }

    fn store_raw(&self, _: &[u8], _: &str) -> Result<EncryptedPayloadHash, PtmError> {
        Err(err_private_tx_manager_not_supported())
    }

    fn send_signed_tx(&self, _: &EncryptedPayloadHash, _: &[String], _: &ExtraMetadata) -> Result<(String, Vec<String>, Vec<u8>), PtmError> {
        Err(err_private_tx_manager_not_supported())
    }

    fn receive_raw(&self, _: &EncryptedPayloadHash) -> Result<(Option<Vec<u8>>, String, Option<ExtraMetadata>), PtmError> {
        Err(err_private_tx_manager_not_supported())
    }

    fn is_sender(&self, _: &EncryptedPayloadHash) -> Result<bool, PtmError> {
        Err(err_private_tx_manager_not_supported())
    }

    fn groups(&self) -> Result<Vec<PrivacyGroup>, PtmError> {
        Err(err_private_tx_manager_not_supported())
    }

    fn get_participants(&self, _: &EncryptedPayloadHash) -> Result<Vec<String>, PtmError> {
        Err(err_private_tx_manager_not_supported())
    }

    fn get_mandatory(&self, _: &EncryptedPayloadHash) -> Result<Vec<String>, PtmError> {
        Err(err_private_tx_manager_not_supported())
    }

    fn receive(&self, data: &EncryptedPayloadHash) -> Result<(String, Vec<String>, Option<Vec<u8>>, Option<ExtraMetadata>), PtmError> {
        if empty_encrypted_payload_hash(data) {
            return Ok((String::new(), vec![], None, None));
        }
        let cache_key = String::from_utf8_lossy(data.bytes()).into_owned();
        if let Some(item) = self.c.get(&cache_key) {
            return Ok((String::new(), vec![], item.payload, Some(item.extra)));
        }
        let (private_payload, ac_hashes, ac_merkle_root) = self.receive_payload(data).map_err(PtmError)?;
        let extra = ExtraMetadata { ac_hashes, ac_merkle_root, ..Default::default() };
        // Go caches even a nil payload
        self.c.set(&cache_key, Item { payload: private_payload.clone(), extra: extra.clone() });
        Ok((String::new(), vec![], private_payload, Some(extra)))
    }

    fn name(&self) -> String {
        "Constellation".into()
    }

    fn has_feature(&self, _: Feature) -> bool {
        false
    }

    fn is_constellation(&self) -> bool {
        true
    }
}
