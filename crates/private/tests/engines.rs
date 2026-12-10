//! Ports of `engine/common_test.go`, `notinuse/notInUsePrivateTxManager_test.go`,
//! `qlightptm/caching_proxy_test.go` and tests of constellation and the TTL cache.

use quorum_common::{bytes_to_encrypted_payload_hash, DecryptRequest, EncryptedPayloadHash};
use quorum_private::cache::{Cache, PrivateCacheItem};
use quorum_private::engine::*;
use quorum_private::notinuse::{DbUpgradePrivateTransactionManager, PrivateTransactionManager as NotInUse};
use quorum_private::qlightptm::{CachablePrivateTransactionData, CachingProxyTxManager};
use quorum_private::testutil::{MockServer, ServerResponse};
use quorum_private::{PrivateTransactionManager, RpcClientCaller};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;

// ---- engine/common_test.go ----

#[test]
fn privacy_flag_when_typical() {
    let flag = PrivacyFlagType(PRIVACY_FLAG_PARTY_PROTECTION.0 | PRIVACY_FLAG_STATE_VALIDATION.0);
    assert!(flag.has(PRIVACY_FLAG_STATE_VALIDATION));
}

#[test]
fn privacy_flag_when_checking_multiple_flags() {
    assert!(!PRIVACY_FLAG_PARTY_PROTECTION.has(PrivacyFlagType(PRIVACY_FLAG_STATE_VALIDATION.0 | PRIVACY_FLAG_PARTY_PROTECTION.0)));
}

#[test]
fn privacy_flag_when_checking_multiple_flags_array() {
    let flag = PrivacyFlagType(PRIVACY_FLAG_STATE_VALIDATION.0 | PRIVACY_FLAG_PARTY_PROTECTION.0);
    assert!(flag.has_all(&[PRIVACY_FLAG_STATE_VALIDATION, PRIVACY_FLAG_PARTY_PROTECTION]));
}

#[test]
fn privacy_flag_standard_private() {
    assert!(PRIVACY_FLAG_STANDARD_PRIVATE.is_standard_private());
    assert!(PRIVACY_FLAG_PARTY_PROTECTION.is_not_standard_private());
}

#[test]
fn privacy_flag_when_private_state_validation() {
    assert!(PRIVACY_FLAG_STATE_VALIDATION.has(PRIVACY_FLAG_PARTY_PROTECTION), "State Validation must have party protection by default");
}

#[test]
fn privacy_flag_when_mandatory_recipients() {
    let flag = PRIVACY_FLAG_MANDATORY_RECIPIENTS;
    assert!(flag.validate().is_ok());
    assert!(flag.has(PRIVACY_FLAG_MANDATORY_RECIPIENTS));
    assert!(PRIVACY_FLAG_STATE_VALIDATION.has(flag));
}

#[test]
fn privacy_flag_validate() {
    assert!(PRIVACY_FLAG_STATE_VALIDATION.validate().is_ok());
    assert_eq!(PrivacyFlagType(4).validate().unwrap_err().to_string(), "invalid privacy flag");
}

#[test]
fn feature_set_has_feature() {
    let fs = FeatureSet::new(&[PRIVACY_ENHANCEMENTS, MULTI_TENANCY, MULTIPLE_PRIVATE_STATES, MANDATORY_RECIPIENTS]);
    assert!(fs.has_feature(MANDATORY_RECIPIENTS));
    assert!(fs.has_feature(MULTIPLE_PRIVATE_STATES));
    assert_eq!((NONE.0, PRIVACY_ENHANCEMENTS.0, MULTI_TENANCY.0, MULTIPLE_PRIVATE_STATES.0, MANDATORY_RECIPIENTS.0), (0, 1, 2, 4, 8));
    assert!(!FeatureSet::new(&[PRIVACY_ENHANCEMENTS]).has_feature(MULTI_TENANCY));
}

#[test]
fn engine_error_texts() {
    assert_eq!(err_private_tx_manager_not_in_use().0, "private transaction manager is not in use");
    assert_eq!(err_private_tx_manager_not_ready().0, "private transaction manager is not ready");
    assert_eq!(err_private_tx_manager_not_supported().0, "private transaction manager does not support this operation");
    assert_eq!(err_private_tx_manager_does_not_support_privacy_enhancements().0, "private transaction manager does not support privacy enhancements");
    assert_eq!(err_private_tx_manager_does_not_support_mandatory_recipients().0, "private transaction manager does not support mandatory recipients");
    assert_eq!((PRIVACY_GROUP_RESIDENT, PRIVACY_GROUP_LEGACY, PRIVACY_GROUP_PANTHEON), ("RESIDENT", "LEGACY", "PANTHEON"));
}

#[test]
fn privacy_group_json() {
    let g = PrivacyGroup { type_: "RESIDENT".into(), name: "n".into(), privacy_group_id: "id".into(), description: "d<".into(), from: String::new(), members: None };
    assert_eq!(g.to_json(), r#"{"type":"RESIDENT","name":"n","privacyGroupId":"id","description":"d\u003c","from":"","members":null}"#);
    let back = PrivacyGroup::from_json_value(&serde_json::from_str::<Value>(&g.to_json()).unwrap()).unwrap();
    assert_eq!(back, g);
}

// ---- notinuse ----

#[test]
fn notinuse_name() {
    assert_eq!(NotInUse.name(), "NotInUse");
    assert!(!NotInUse.has_feature(PRIVACY_ENHANCEMENTS));
}

#[test]
fn notinuse_returns_errors() {
    let ptm = NotInUse;
    assert_eq!(ptm.send(&[], "", &[], &ExtraMetadata::default()).unwrap_err(), err_private_tx_manager_not_in_use());
    assert_eq!(ptm.store_raw(&[], "").unwrap_err(), err_private_tx_manager_not_in_use());
    assert_eq!(ptm.receive_raw(&EncryptedPayloadHash::default()).unwrap_err(), err_private_tx_manager_not_in_use());
    assert_eq!(ptm.send_signed_tx(&EncryptedPayloadHash::default(), &[], &ExtraMetadata::default()).unwrap_err(), err_private_tx_manager_not_in_use());
    assert_eq!(ptm.encrypt_payload(&[], "", &[], &ExtraMetadata::default()).unwrap_err(), err_private_tx_manager_not_in_use());
    assert_eq!(ptm.decrypt_payload(&DecryptRequest::default()).unwrap_err(), err_private_tx_manager_not_supported());
}

#[test]
fn notinuse_receive_returns_empty() {
    let (_, _, data, meta) = NotInUse.receive(&EncryptedPayloadHash::default()).unwrap();
    assert!(data.is_none() && meta.is_none());
}

#[test]
#[should_panic(expected = "implement me")]
fn notinuse_is_sender_panics() {
    let _ = NotInUse.is_sender(&EncryptedPayloadHash::default());
}

#[test]
#[should_panic(expected = "implement me")]
fn notinuse_groups_panics() {
    let _ = NotInUse.groups();
}

#[test]
fn dbupgrade_manager() {
    let ptm = DbUpgradePrivateTransactionManager::default();
    assert_eq!(ptm.name(), "dbupgrade");
    assert!(ptm.has_feature(MULTIPLE_PRIVATE_STATES));
    assert!(!ptm.has_feature(PRIVACY_ENHANCEMENTS));
    let g = ptm.groups().unwrap();
    assert_eq!(g.len(), 1);
    assert_eq!((g[0].type_.as_str(), g[0].name.as_str(), g[0].privacy_group_id.as_str(), g[0].description.as_str(), g[0].members.clone()), ("resident", "private", "private", "default resident group", None));
    // everything else is the embedded not-in-use manager
    assert_eq!(ptm.store_raw(&[], "").unwrap_err(), err_private_tx_manager_not_in_use());
}

// ---- qlightptm ----

fn h(s: &str) -> EncryptedPayloadHash {
    bytes_to_encrypted_payload_hash(s.as_bytes())
}

fn payload_hex() -> String {
    format!("0x{}", hex::encode(b"payload"))
}

fn cache_item(cp: &CachingProxyTxManager, hash: &str, sender: &str, is_sender: bool) {
    cp.cache(&CachablePrivateTransactionData {
        hash: h(hash),
        quorum_private_tx_data: QuorumPayloadExtra { payload: payload_hex(), extra_meta_data: Some(ExtraMetadata { sender: sender.into(), ..Default::default() }), is_sender },
    })
    .unwrap();
}

#[test]
fn caching_proxy_receive_with_data_available_in_cache() {
    let cp = CachingProxyTxManager::new();
    cache_item(&cp, "encryptedpayloadhash1", "sender1", false);
    cache_item(&cp, "encryptedpayloadhash2", "sender2", true);
    let (sender, _, payload, extra) = cp.receive(&h("encryptedpayloadhash1")).unwrap();
    assert_eq!(sender, "sender1");
    assert_eq!(payload.unwrap(), b"payload");
    assert!(extra.is_some());
    assert!(!cp.is_sender(&h("encryptedpayloadhash1")).unwrap());
    assert!(cp.is_sender(&h("encryptedpayloadhash2")).unwrap());
}

#[test]
fn caching_proxy_receive_with_data_not_available_in_cache() {
    let cp = CachingProxyTxManager::new();
    cp.check_and_add_empty_to_cache(&h("encryptedpayloadhash1"));
    let (_, _, payload, extra) = cp.receive(&h("encryptedpayloadhash1")).unwrap();
    assert!(payload.is_none() && extra.is_none());
    assert!(!cp.is_sender(&h("encryptedpayloadhash1")).unwrap());
    // an existing item is not overwritten by the empty marker
    cache_item(&cp, "encryptedpayloadhash3", "s3", true);
    cp.check_and_add_empty_to_cache(&h("encryptedpayloadhash3"));
    assert!(cp.receive(&h("encryptedpayloadhash3")).unwrap().2.is_some());
}

type CallLog = Arc<Mutex<Vec<(String, Vec<Value>)>>>;

struct MockRpc {
    log: CallLog,
    reply: Box<dyn Fn(&str, &[Value]) -> Result<Value, String> + Send + Sync>,
}

impl RpcClientCaller for MockRpc {
    fn call(&self, method: &str, args: Vec<Value>) -> Result<Value, String> {
        self.log.lock().unwrap().push((method.to_string(), args.clone()));
        (self.reply)(method, &args)
    }
}

fn mock(reply: impl Fn(&str, &[Value]) -> Result<Value, String> + Send + Sync + 'static) -> (Arc<MockRpc>, CallLog) {
    let log: CallLog = Arc::new(Mutex::new(vec![]));
    (Arc::new(MockRpc { log: log.clone(), reply: Box::new(reply) }), log)
}

fn sender1_reply() -> Value {
    json!({"Payload": payload_hex(), "ExtraMetaData": {"ACHashes": [], "ACMerkleRoot": "0x0000000000000000000000000000000000000000000000000000000000000000", "PrivacyFlag": 0, "ManagedParties": null, "Sender": "sender1", "MandatoryRecipients": null}, "IsSender": false})
}

#[test]
fn caching_proxy_receive_with_data_missing_from_cache_available_remotely() {
    let cp = CachingProxyTxManager::new();
    let (rpc, log) = mock(|_, _| Ok(sender1_reply()));
    cp.set_rpc_client_caller(rpc);
    let (sender, _, payload, extra) = cp.receive(&h("encryptedpayloadhash1")).unwrap();
    assert_eq!(sender, "sender1");
    assert_eq!(payload.unwrap(), b"payload");
    assert!(extra.is_some());
    assert_eq!(*log.lock().unwrap(), vec![("eth_getQuorumPayloadExtra".to_string(), vec![json!(h("encryptedpayloadhash1").hex())])]);
    // second call is served from the cache
    cp.receive(&h("encryptedpayloadhash1")).unwrap();
    assert_eq!(log.lock().unwrap().len(), 1);
}

#[test]
fn caching_proxy_receive_with_data_missing_from_cache_unavailable_remotely() {
    let cp = CachingProxyTxManager::new();
    let (rpc, _) = mock(|_, _| Ok(Value::Null));
    cp.set_rpc_client_caller(rpc);
    let (sender, _, payload, extra) = cp.receive(&h("encryptedpayloadhash1")).unwrap();
    assert_eq!(sender, "");
    assert!(payload.is_none() && extra.is_none());
}

#[test]
fn caching_proxy_receive_with_data_missing_from_cache_and_rpc_error() {
    let cp = CachingProxyTxManager::new();
    let (rpc, _) = mock(|_, _| Err("RPC Error".into()));
    cp.set_rpc_client_caller(rpc);
    assert_eq!(cp.receive(&h("encryptedpayloadhash1")).unwrap_err().0, "RPC Error");
}

fn decrypt_request() -> DecryptRequest {
    DecryptRequest { sender_key: b"sender1".to_vec(), cipher_text: b"ciphertext".to_vec(), cipher_text_nonce: b"nonce".to_vec(), recipient_boxes: vec![], recipient_nonce: b"nonce".to_vec(), recipient_keys: vec![] }
}

#[test]
fn caching_proxy_decrypt_payload_success() {
    let cp = CachingProxyTxManager::new();
    let (rpc, log) = mock(|_, _| Ok(sender1_reply()));
    cp.set_rpc_client_caller(rpc);
    let (payload, extra) = cp.decrypt_payload(&decrypt_request()).unwrap();
    assert_eq!(extra.sender, "sender1");
    assert_eq!(payload, b"payload");
    let calls = log.lock().unwrap();
    assert_eq!(calls[0].0, "eth_decryptQuorumPayload");
    // the argument is the hex of json.Marshal(DecryptRequest)
    let arg = calls[0].1[0].as_str().unwrap();
    let bytes = hex::decode(arg.strip_prefix("0x").unwrap()).unwrap();
    assert_eq!(String::from_utf8(bytes).unwrap(), "{\"senderKey\":\"c2VuZGVyMQ==\",\"cipherText\":\"Y2lwaGVydGV4dA==\",\"cipherTextNonce\":\"bm9uY2U=\",\"recipientBoxes\":null,\"recipientNonce\":\"bm9uY2U=\",\"recipientKeys\":null}");
}

#[test]
fn caching_proxy_decrypt_payload_error_in_call() {
    let cp = CachingProxyTxManager::new();
    let (rpc, _) = mock(|_, _| Err("RPC Error".into()));
    cp.set_rpc_client_caller(rpc);
    assert_eq!(cp.decrypt_payload(&decrypt_request()).unwrap_err().0, "RPC Error");
}

#[test]
fn caching_proxy_decrypt_payload_invalid_payload_hex() {
    let cp = CachingProxyTxManager::new();
    let (rpc, _) = mock(|_, _| Ok(json!({"Payload": "0"})));
    cp.set_rpc_client_caller(rpc);
    assert_eq!(cp.decrypt_payload(&decrypt_request()).unwrap_err().0, "Invalid payload hex");
    let (rpc, _) = mock(|_, _| Ok(json!({"Payload": "0xzz"})));
    cp.set_rpc_client_caller(rpc);
    assert_eq!(cp.decrypt_payload(&decrypt_request()).unwrap_err().0, "encoding/hex: invalid byte: U+007A 'z'");
}

#[test]
fn caching_proxy_has_rpc_client() {
    let cp = CachingProxyTxManager::new();
    assert!(PrivateTransactionManager::as_has_rpc_client(&cp).is_some());
    assert!(cp.is_qlight());
    assert!(cp.has_feature(PRIVACY_ENHANCEMENTS));
    assert!(!cp.has_feature(MULTI_TENANCY));
    assert_eq!(cp.name(), "CachingP2PProxy");
    // Receive with an empty hash never calls the RPC client
    let (_, _, d, e) = cp.receive(&EncryptedPayloadHash::default()).unwrap();
    assert!(d.is_none() && e.is_none());
}

#[test]
fn caching_proxy_without_rpc_client() {
    let cp = CachingProxyTxManager::new();
    assert_eq!(cp.receive(&h("x")).unwrap_err().0, "rpc client not set");
}

// ---- constellation (only reachable through the unix socket transport) ----

#[test]
fn constellation_send_and_receive() {
    let hash_b64 = quorum_common::base64::encode_std(b"0123456789abcdef");
    let server = MockServer::start_unix(move |req| match req.uri.as_str() {
        "/sendraw" => {
            assert_eq!(req.header("c11n-from"), Some("from-key"));
            assert_eq!(req.header("c11n-to"), Some("a,b"));
            assert_eq!(req.header("Content-Type"), Some("application/octet-stream"));
            assert_eq!(req.body, b"payload bytes");
            // base64.NewDecoder ignores newlines
            ServerResponse::ok(format!("{}\n", hash_b64))
        }
        "/receiveraw" => {
            let key = req.header("c11n-key").unwrap().to_string();
            if key == bytes_to_encrypted_payload_hash(b"missing").to_base64() {
                ServerResponse::status(404)
            } else if key == bytes_to_encrypted_payload_hash(b"broken").to_base64() {
                ServerResponse::status(500)
            } else {
                ServerResponse::ok("received payload")
            }
        }
        other => panic!("unexpected {}", other),
    });
    let c = quorum_private::constellation::new(server.client());
    assert_eq!(c.name(), "Constellation");
    assert!(c.is_constellation());
    assert!(!c.has_feature(PRIVACY_ENHANCEMENTS));
    let (sender, parties, hash) = c.send(b"payload bytes", "from-key", &["a".to_string(), "b".to_string()], &ExtraMetadata::default()).unwrap();
    assert_eq!((sender.as_str(), parties.len()), ("", 0));
    assert_eq!(hash.bytes()[48..], b"0123456789abcdef"[..]);
    // sent payloads are served from the cache (keyed by the raw hash bytes)
    let n = server.captured().len();
    let (_, _, data, _) = c.receive(&hash).unwrap();
    assert_eq!(data.unwrap(), b"payload bytes");
    assert_eq!(server.captured().len(), n);

    // receive from the node
    let (_, _, data, extra) = c.receive(&bytes_to_encrypted_payload_hash(b"abc")).unwrap();
    assert_eq!(data.unwrap(), b"received payload");
    assert!(extra.unwrap().ac_hashes.is_empty());
    // not found is cached as nil
    let missing = bytes_to_encrypted_payload_hash(b"missing");
    assert!(c.receive(&missing).unwrap().2.is_none());
    let n = server.captured().len();
    assert!(c.receive(&missing).unwrap().2.is_none());
    assert_eq!(server.captured().len(), n);
    // server error
    let err = c.receive(&bytes_to_encrypted_payload_hash(b"broken")).unwrap_err();
    assert!(err.0.starts_with("Non-200 status code: &{Status:500 Internal Server Error StatusCode:500 Proto:HTTP/1.1 ProtoMajor:1 ProtoMinor:1 Header:map[Connection:[close] Content-Length:[0]] Body:"), "{}", err);
    // empty hash
    assert!(c.receive(&EncryptedPayloadHash::default()).unwrap().2.is_none());
}

#[test]
fn constellation_unsupported_operations_and_privacy_flags() {
    let server = MockServer::start_unix(|_| ServerResponse::status(500));
    let c = quorum_private::constellation::new(server.client());
    let ns = err_private_tx_manager_not_supported();
    assert_eq!(c.encrypt_payload(&[], "", &[], &ExtraMetadata::default()).unwrap_err(), ns);
    assert_eq!(c.decrypt_payload(&DecryptRequest::default()).unwrap_err(), ns);
    assert_eq!(c.store_raw(&[], "").unwrap_err(), ns);
    assert_eq!(c.send_signed_tx(&EncryptedPayloadHash::default(), &[], &ExtraMetadata::default()).unwrap_err(), ns);
    assert_eq!(c.receive_raw(&EncryptedPayloadHash::default()).unwrap_err(), ns);
    assert_eq!(c.is_sender(&EncryptedPayloadHash::default()).unwrap_err(), ns);
    assert_eq!(c.groups().unwrap_err(), ns);
    assert_eq!(c.get_participants(&EncryptedPayloadHash::default()).unwrap_err(), ns);
    assert_eq!(c.get_mandatory(&EncryptedPayloadHash::default()).unwrap_err(), ns);
    let extra = ExtraMetadata { privacy_flag: PRIVACY_FLAG_PARTY_PROTECTION, ..Default::default() };
    assert_eq!(c.send(b"p", "", &[], &extra).unwrap_err(), err_private_tx_manager_does_not_support_privacy_enhancements());
    assert!(server.captured().is_empty());
    // a failing /sendraw
    let err = c.send(b"p", "", &[], &ExtraMetadata::default()).unwrap_err();
    assert!(err.0.starts_with("Non-200 status code: "), "{}", err);
}

#[test]
fn constellation_over_tcp_is_unsupported_like_go() {
    // constellation addresses http+unix://c/... directly, which a TCP client cannot dial
    let server = MockServer::start_tcp(|_| ServerResponse::ok(""));
    let c = quorum_private::constellation::new(server.client());
    let err = c.send(b"p", "", &[], &ExtraMetadata::default()).unwrap_err();
    assert_eq!(err.0, "unable to submit request (method:POST,path:http+unix://c/sendraw). Cause: Post \"http+unix://c/sendraw\": unsupported protocol scheme \"http+unix\"");
    let err = c.receive(&h("abc")).unwrap_err();
    assert_eq!(err.0, "unable to submit request (method:GET,url:http+unix://c/receiveraw). Cause: Get \"http+unix://c/receiveraw\": unsupported protocol scheme \"http+unix\"");
}

// ---- cache ----

#[test]
fn cache_expiry_and_delete() {
    let c: Cache<PrivateCacheItem> = Cache::new(Duration::from_millis(60), Duration::from_millis(20));
    let item = PrivateCacheItem { payload: Some(vec![1]), extra: ExtraMetadata::default() };
    c.set("k", item.clone());
    c.set("d", item.clone());
    assert_eq!(c.get("k"), Some(item.clone()));
    c.delete("d");
    assert_eq!(c.get("d"), None);
    std::thread::sleep(Duration::from_millis(120));
    assert_eq!(c.get("k"), None, "expired items are not returned");
    c.set("k", item.clone());
    assert_eq!(c.get("k"), Some(item));
    assert_eq!((quorum_private::cache::DEFAULT_EXPIRATION, quorum_private::cache::CLEANUP_INTERVAL), (Duration::from_secs(300), Duration::from_secs(300)));
}
