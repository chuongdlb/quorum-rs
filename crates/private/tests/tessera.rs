//! Port of `private/engine/tessera/tessera_test.go`, `tessera_version_checker_test.go` and
//! `tessera_version_reader_test.go`. The Go tests share one `httptest` server and communicate
//! through channels; here every test owns a `MockServer` and inspects the captured requests.

use quorum_common::{base64, bytes_to_encrypted_payload_hash, empty_hash, EncryptedPayloadHash, EncryptedPayloadHashes, Hash};
use quorum_private::engine::*;
use quorum_private::tessera::{self, version, TesseraPrivateTxManager};
use quorum_private::testutil::{MockServer, ServerRequest, ServerResponse};
use quorum_private::PrivateTransactionManager;
use serde_json::{json, Value};

fn arbitrary_hash() -> EncryptedPayloadHash {
    bytes_to_encrypted_payload_hash(b"arbitrary")
}
fn arbitrary_hash1() -> EncryptedPayloadHash {
    bytes_to_encrypted_payload_hash(b"arbitrary1")
}
fn not_found_hash() -> EncryptedPayloadHash {
    bytes_to_encrypted_payload_hash(b"not found")
}
fn no_metadata_hash() -> EncryptedPayloadHash {
    bytes_to_encrypted_payload_hash(b"no private extra data")
}
const PAYLOAD: &[u8] = b"arbitrary private payload";
const FROM: &str = "arbitraryFrom";
fn to() -> Vec<String> {
    vec!["arbitraryTo1".into(), "arbitraryTo2".into()]
}
fn mandatory() -> Vec<String> {
    vec!["arbitraryTo2".into()]
}
fn root() -> Hash {
    Hash::from_string("arbitrary root hash")
}
fn root_b64() -> String {
    base64::encode_std(&root().0)
}
fn extra() -> ExtraMetadata {
    ExtraMetadata { ac_hashes: EncryptedPayloadHashes::from_base64s(&[arbitrary_hash().to_base64()]).unwrap(), ac_merkle_root: root(), privacy_flag: PRIVACY_FLAG_PARTY_PROTECTION, ..Default::default() }
}
fn extra_mandatory() -> ExtraMetadata {
    ExtraMetadata { ac_hashes: EncryptedPayloadHashes::from_base64s(&[arbitrary_hash().to_base64()]).unwrap(), privacy_flag: PRIVACY_FLAG_MANDATORY_RECIPIENTS, mandatory_recipients: mandatory(), ..Default::default() }
}

fn path_unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap());
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

fn groups_json() -> Vec<u8> {
    serde_json::to_vec(&json!([
        {"type":"RESIDENT","name":"RG1","privacyGroupId":"RG1","description":"Resident Group 1","from":"","members":["AAA","BBB"]},
        {"type":"LEGACY","name":"LEGACY1","privacyGroupId":"LEGACY1","description":"Legacy Group 1","from":"","members":["LEG1","LEG2"]},
        {"type":"PANTHEON","name":"P1","privacyGroupId":"P1","description":"Pantheon Group 1","from":"","members":["P1","P2"]},
    ]))
    .unwrap()
}

/// The handlers of `setup()`; `octet_stream` selects `MockSendSignedTxOctetStreamAPIHandlerFunc`.
fn handler(octet_stream: bool) -> impl Fn(&ServerRequest) -> ServerResponse + Send + Sync + 'static {
    move |req| {
        let path = req.uri.split('?').next().unwrap();
        if path == "/send" {
            let _: Value = serde_json::from_slice(&req.body).unwrap();
            return ServerResponse::ok(serde_json::to_vec(&json!({"key": arbitrary_hash().to_base64(), "managedParties": ["ArbitraryPublicKey"], "senderKey": ""})).unwrap());
        }
        if path == "/groups/resident" {
            return ServerResponse::ok(groups_json());
        }
        if path == "/sendsignedtx" {
            if octet_stream {
                return ServerResponse::ok(bytes_to_encrypted_payload_hash(&req.body).to_base64());
            }
            return ServerResponse::ok(serde_json::to_vec(&json!({"key": arbitrary_hash().to_base64(), "managedParties": null, "senderKey": ""})).unwrap());
        }
        if let Some(rest) = path.strip_prefix("/transaction/") {
            if let Some(h) = rest.strip_suffix("/mandatory") {
                if path_unescape(h) == not_found_hash().to_base64() {
                    return ServerResponse::status(404);
                }
                return ServerResponse::ok(mandatory().join(","));
            }
            let hash = path_unescape(rest);
            if hash == not_found_hash().to_base64() {
                return ServerResponse::status(404);
            }
            let body = if hash == no_metadata_hash().to_base64() {
                json!({"payload": base64::encode_std(PAYLOAD), "affectedContractTransactions": null, "execHash": "", "privacyFlag": 0, "managedParties": ["ArbitraryPublicKey"], "senderKey": ""})
            } else {
                json!({"payload": base64::encode_std(PAYLOAD), "affectedContractTransactions": extra().ac_hashes.to_base64s(), "execHash": root_b64(), "privacyFlag": 1, "managedParties": ["ArbitraryPublicKey"], "senderKey": ""})
            };
            return ServerResponse::ok(serde_json::to_vec(&body).unwrap());
        }
        ServerResponse::status(404)
    }
}

fn new_tessera(server: &MockServer, version: &str) -> TesseraPrivateTxManager {
    tessera::new(server.client(), version.as_bytes())
}

fn json_body(r: &ServerRequest) -> Value {
    serde_json::from_slice(&r.body).unwrap()
}

fn last(server: &MockServer, path: &str) -> ServerRequest {
    server.captured().into_iter().rev().find(|r| r.uri.starts_with(path)).unwrap_or_else(|| panic!("no request to {}", path))
}

fn verify_headers(r: &ServerRequest, ct: &str) {
    assert_eq!(r.header("Content-type"), Some(ct), "Content-type");
    assert_eq!(r.header("Accept"), Some(ct), "Accept");
}

fn str_vec(v: &Value) -> Vec<String> {
    v.as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect()
}

#[test]
fn groups() {
    let s = MockServer::start_tcp(handler(false));
    let t = new_tessera(&s, "2.0.0");
    let groups = t.groups().unwrap();
    assert_eq!(groups.len(), 3, "There should be three groups");
    let want = [("RG1", "RESIDENT", ["AAA", "BBB"]), ("LEGACY1", "LEGACY", ["LEG1", "LEG2"]), ("P1", "PANTHEON", ["P1", "P2"])];
    for (g, (name, ty, members)) in groups.iter().zip(want) {
        assert_eq!(g.name, name);
        assert_eq!(g.privacy_group_id, name);
        assert_eq!(g.type_, ty);
        assert_eq!(g.members.as_deref(), Some(&members.map(String::from)[..]));
    }
}

fn check_send_request(r: &ServerRequest, e: &ExtraMetadata, flag: u64) {
    let b = json_body(r);
    assert_eq!(b["payload"], base64::encode_std(PAYLOAD), "request.payload");
    assert_eq!(b["from"], FROM, "request.from");
    assert_eq!(str_vec(&b["to"]), to(), "request.to");
    assert_eq!(b["privacyFlag"], flag, "request.privacyFlag");
    assert_eq!(str_vec(&b["affectedContractTransactions"]), e.ac_hashes.to_base64s(), "request.affectedContractTransactions");
}

#[test]
fn send_when_typical() {
    let s = MockServer::start_tcp(handler(false));
    let t = new_tessera(&s, "2.0.0");
    let (_, _, hash) = t.send(PAYLOAD, FROM, &to(), &extra()).unwrap();
    let r = last(&s, "/send");
    verify_headers(&r, "application/json");
    check_send_request(&r, &extra(), 1);
    assert_eq!(json_body(&r)["execHash"], root_b64(), "request.execHash");
    assert_eq!(hash, arbitrary_hash(), "returned hash");
}

#[test]
fn send_when_typical_multi_tenancy() {
    let s = MockServer::start_tcp(handler(false));
    let t = new_tessera(&s, "2.1");
    let (_, _, hash) = t.send(PAYLOAD, FROM, &to(), &extra()).unwrap();
    let r = last(&s, "/send");
    verify_headers(&r, "application/vnd.tessera-2.1+json");
    check_send_request(&r, &extra(), 1);
    assert_eq!(json_body(&r)["execHash"], root_b64());
    assert_eq!(hash, arbitrary_hash());
}

#[test]
fn send_when_version_does_not_support_privacy_enhancements() {
    let s = MockServer::start_tcp(handler(false));
    let t = new_tessera(&s, "0.10-SNAPSHOT");
    assert!(!t.has_feature(PRIVACY_ENHANCEMENTS), "the supplied version does not support privacy enhancements");
    let err = t.send(PAYLOAD, FROM, &to(), &extra()).unwrap_err();
    assert_eq!(err, err_private_tx_manager_does_not_support_privacy_enhancements());
}

#[test]
fn send_when_typical_mandatory_recipients() {
    let s = MockServer::start_tcp(handler(false));
    let t = new_tessera(&s, "4.0");
    let (_, _, hash) = t.send(PAYLOAD, FROM, &to(), &extra_mandatory()).unwrap();
    let r = last(&s, "/send");
    verify_headers(&r, "application/vnd.tessera-4.0+json");
    check_send_request(&r, &extra_mandatory(), 2);
    assert_eq!(hash, arbitrary_hash());
    assert_eq!(str_vec(&json_body(&r)["mandatoryRecipients"]), mandatory(), "request.mandatoryRecipients");
}

#[test]
fn send_when_supports_enhanced_privacy_but_not_mandatory_recipients() {
    let s = MockServer::start_tcp(handler(false));
    let t = new_tessera(&s, "3.0");
    assert!(t.has_feature(MULTI_TENANCY));
    assert!(t.has_feature(MULTIPLE_PRIVATE_STATES));
    assert!(!t.has_feature(MANDATORY_RECIPIENTS), "the supplied version does not support mandatory recipients");
    let err = t.send(PAYLOAD, FROM, &to(), &extra_mandatory()).unwrap_err();
    assert_eq!(err, err_private_tx_manager_does_not_support_mandatory_recipients());
}

#[test]
fn send_raw_when_version_does_not_support_privacy_enhancements() {
    let s = MockServer::start_tcp(handler(true));
    let t = new_tessera(&s, "0.10-SNAPSHOT");
    assert!(!t.has_feature(PRIVACY_ENHANCEMENTS));
    let err = t.send_signed_tx(&arbitrary_hash(), &to(), &extra()).unwrap_err();
    assert_eq!(err, err_private_tx_manager_does_not_support_privacy_enhancements());

    // send a standard private transaction and check that the old version of /sendsignedtx is used
    // caching incomplete item
    t.receive_raw(&no_metadata_hash()).unwrap();
    // caching complete item
    t.send_signed_tx(&no_metadata_hash(), &to(), &ExtraMetadata { privacy_flag: PRIVACY_FLAG_STANDARD_PRIVATE, ..Default::default() }).unwrap();
    let r = last(&s, "/sendsignedtx");
    assert_eq!(r.header("Content-Type"), Some("application/octet-stream"));
    assert_eq!(r.body, no_metadata_hash().bytes().to_vec(), "the raw hash is the body");
    assert_eq!(r.header("C11n-To"), Some("arbitraryTo1,arbitraryTo2"));
    let (_, _, _, actual) = t.receive(&no_metadata_hash()).unwrap();
    assert_eq!(actual.unwrap().privacy_flag, PRIVACY_FLAG_STANDARD_PRIVATE, "cached privacy flag");
}

fn check_received(e: &ExtraMetadata) {
    assert_eq!(e.ac_hashes, extra().ac_hashes, "returned affected contract transaction hashes");
    assert_eq!(e.ac_merkle_root, extra().ac_merkle_root, "returned merkle root");
    assert_eq!(e.privacy_flag, extra().privacy_flag, "returned privacy flag");
}

#[test]
fn receive_when_typical() {
    let s = MockServer::start_tcp(handler(false));
    let t = new_tessera(&s, "2.0.0");
    let (_, _, _, e) = t.receive(&arbitrary_hash1()).unwrap();
    let r = last(&s, "/transaction/");
    verify_headers(&r, "application/json");
    assert_eq!(path_unescape(r.uri.split('?').next().unwrap().trim_start_matches("/transaction/")), arbitrary_hash1().to_base64(), "requested hash");
    assert!(r.uri.ends_with("?isRaw=false"));
    check_received(&e.unwrap());
}

#[test]
fn receive_when_typical_multitenancy() {
    let s = MockServer::start_tcp(handler(false));
    let t = new_tessera(&s, "2.1");
    let (_, _, _, e) = t.receive(&arbitrary_hash1()).unwrap();
    let r = last(&s, "/transaction/");
    verify_headers(&r, "application/vnd.tessera-2.1+json");
    assert_eq!(path_unescape(r.uri.split('?').next().unwrap().trim_start_matches("/transaction/")), arbitrary_hash1().to_base64());
    check_received(&e.unwrap());
}

#[test]
fn receive_when_payload_not_found() {
    let s = MockServer::start_tcp(handler(false));
    let t = new_tessera(&s, "2.0.0");
    let (_, _, data, _) = t.receive(&not_found_hash()).unwrap();
    let r = last(&s, "/transaction/");
    verify_headers(&r, "application/json");
    assert_eq!(path_unescape(r.uri.split('?').next().unwrap().trim_start_matches("/transaction/")), not_found_hash().to_base64());
    assert!(data.is_none(), "returned payload when not found");
    assert_eq!(s.captured().len(), 1, "a 404 is not retried");
}

#[test]
fn receive_when_encrypted_payload_hash_is_empty() {
    let s = MockServer::start_tcp(handler(false));
    let t = new_tessera(&s, "2.0.0");
    let (_, _, data, extra) = t.receive(&EncryptedPayloadHash::default()).unwrap();
    assert!(s.captured().is_empty(), "no request is actually sent");
    assert!(data.is_none() && extra.is_none());
}

#[test]
fn receive_when_having_payload_but_no_private_extra_metadata() {
    let s = MockServer::start_tcp(handler(false));
    let t = new_tessera(&s, "2.0.0");
    let (_, _, data, e) = t.receive(&no_metadata_hash()).unwrap();
    let r = last(&s, "/transaction/");
    verify_headers(&r, "application/json");
    assert_eq!(data.unwrap(), PAYLOAD);
    let e = e.unwrap();
    assert!(e.ac_hashes.is_empty(), "returned affected contract transaction hashes");
    assert!(empty_hash(&e.ac_merkle_root), "returned merkle root");
    assert_eq!(e.managed_parties, vec!["ArbitraryPublicKey"]);
}

#[test]
fn send_signed_tx_when_typical() {
    let s = MockServer::start_tcp(handler(false));
    let t = new_tessera(&s, "2.0.0");
    t.send_signed_tx(&arbitrary_hash(), &to(), &extra()).unwrap();
    let r = last(&s, "/sendsignedtx");
    verify_headers(&r, "application/json");
    let b = json_body(&r);
    assert_eq!(str_vec(&b["to"]), to(), "request.to");
    assert_eq!(str_vec(&b["affectedContractTransactions"]), extra().ac_hashes.to_base64s());
    assert_eq!(b["execHash"], root_b64(), "request.execHash");
    assert_eq!(b["hash"], base64::encode_std(arbitrary_hash().bytes()));
}

#[test]
fn send_signed_tx_when_typical_mandatory_recipients() {
    let s = MockServer::start_tcp(handler(false));
    let t = new_tessera(&s, "4.0");
    t.send_signed_tx(&arbitrary_hash(), &to(), &extra_mandatory()).unwrap();
    let r = last(&s, "/sendsignedtx");
    verify_headers(&r, "application/vnd.tessera-4.0+json");
    let b = json_body(&r);
    assert_eq!(str_vec(&b["to"]), to());
    assert_eq!(str_vec(&b["affectedContractTransactions"]), extra_mandatory().ac_hashes.to_base64s());
    assert_eq!(b["privacyFlag"], 2);
    assert_eq!(str_vec(&b["mandatoryRecipients"]), extra_mandatory().mandatory_recipients);
    assert!(b.get("execHash").is_none(), "execHash is omitted when empty");
}

#[test]
fn send_signed_tx_when_tessera_does_not_support_mandatory_recipients() {
    let s = MockServer::start_tcp(handler(false));
    let t = new_tessera(&s, "3.0");
    assert!(t.has_feature(MULTI_TENANCY) && t.has_feature(MULTIPLE_PRIVATE_STATES));
    assert!(!t.has_feature(MANDATORY_RECIPIENTS));
    let err = t.send_signed_tx(&arbitrary_hash(), &to(), &extra_mandatory()).unwrap_err();
    assert_eq!(err, err_private_tx_manager_does_not_support_mandatory_recipients());
}

#[test]
fn receive_when_caching_raw_payload() {
    let s = MockServer::start_tcp(handler(false));
    let t = new_tessera(&s, "2.0.0");
    // caching incomplete item
    t.receive_raw(&no_metadata_hash()).unwrap();
    assert!(last(&s, "/transaction/").uri.ends_with("?isRaw=true"));
    // caching complete item
    t.send_signed_tx(&no_metadata_hash(), &to(), &extra()).unwrap();
    let n = s.captured().len();
    let (_, _, _, e) = t.receive(&no_metadata_hash()).unwrap();
    assert_eq!(s.captured().len(), n, "served from the cache");
    check_received(&e.unwrap());
}

#[test]
fn get_mandatory_valid() {
    let s = MockServer::start_tcp(handler(false));
    let t = new_tessera(&s, "4.0");
    assert_eq!(t.get_mandatory(&arbitrary_hash()).unwrap(), mandatory());
}

#[test]
fn get_mandatory_not_found() {
    let s = MockServer::start_tcp(handler(false));
    let t = new_tessera(&s, "4.0");
    let err = t.get_mandatory(&not_found_hash()).unwrap_err();
    assert!(err.0.starts_with("Non-200 status code"), "{}", err);
}

// ---- over a unix domain socket (the transport tessera is normally reached on) ----

#[test]
fn unix_socket_send_receive_groups() {
    let s = MockServer::start_unix(handler(false));
    let t = new_tessera(&s, "2.1");
    let (_, parties, hash) = t.send(PAYLOAD, FROM, &to(), &extra()).unwrap();
    assert_eq!(hash, arbitrary_hash());
    assert_eq!(parties, vec!["ArbitraryPublicKey"]);
    let r = last(&s, "/send");
    verify_headers(&r, "application/vnd.tessera-2.1+json");
    assert_eq!(r.header("Host"), Some("c"));
    assert!(r.header("User-Agent").unwrap().starts_with("quorum-v"));
    let (_, _, _, e) = t.receive(&arbitrary_hash1()).unwrap();
    check_received(&e.unwrap());
    assert_eq!(t.groups().unwrap().len(), 3);
}

// ---- wire format (byte-exact JSON as Go's json.Encoder writes it) ----

#[test]
fn send_request_wire_bytes() {
    let s = MockServer::start_tcp(handler(false));
    let t = new_tessera(&s, "4.0");
    t.send(b"\x00<a>&", "", &["to1".to_string()], &ExtraMetadata::default()).unwrap();
    let r = last(&s, "/send");
    assert_eq!(String::from_utf8(r.body.clone()).unwrap(), "{\"payload\":\"ADxhPiY=\",\"to\":[\"to1\"],\"affectedContractTransactions\":[],\"privacyFlag\":0,\"mandatoryRecipients\":null}\n");
    assert_eq!(r.method, "POST");
    assert_eq!(r.header("Content-Length"), Some(r.body.len().to_string().as_str()));
}

#[test]
fn store_raw_and_encrypt_decrypt_payload() {
    let s = MockServer::start_tcp(|req| match req.uri.as_str() {
        "/storeraw" => ServerResponse::ok(serde_json::to_vec(&json!({"key": arbitrary_hash().to_base64()})).unwrap()),
        "/encodedpayload/create" => ServerResponse::ok(r#"{"senderKey":"AQI=","cipherText":"Aw==","cipherTextNonce":"BA==","recipientBoxes":["Qm94"],"recipientNonce":"BQ==","recipientKeys":["k1"]}"#),
        "/encodedpayload/decrypt" => ServerResponse::ok(serde_json::to_vec(&json!({"payload": base64::encode_std(PAYLOAD), "affectedContractTransactions": [], "execHash": "", "privacyFlag": 3})).unwrap()),
        other => panic!("unexpected {}", other),
    });
    let t = new_tessera(&s, "2.0.0");
    let h = t.store_raw(PAYLOAD, "me").unwrap();
    assert_eq!(h, arbitrary_hash());
    assert_eq!(String::from_utf8(last(&s, "/storeraw").body).unwrap(), format!("{{\"payload\":\"{}\",\"from\":\"me\"}}\n", base64::encode_std(PAYLOAD)));
    // the incomplete item is cached
    let (data, sender, e) = t.receive_raw(&h).unwrap();
    assert_eq!((data.unwrap(), sender.as_str()), (PAYLOAD.to_vec(), "me"));
    assert_eq!(e.unwrap().managed_parties, vec!["me"]);

    let enc = t.encrypt_payload(PAYLOAD, "me", &to(), &extra()).unwrap();
    assert_eq!(String::from_utf8(enc).unwrap(), r#"{"senderKey":"AQI=","cipherText":"Aw==","cipherTextNonce":"BA==","recipientBoxes":["Qm94"],"recipientNonce":"BQ==","recipientKeys":["k1"]}"#);
    let body = String::from_utf8(last(&s, "/encodedpayload/create").body).unwrap();
    assert!(body.contains("\"privacyFlag\":1,\"mandatoryRecipients\":null}"), "{}", body);

    let req = quorum_common::DecryptRequest { sender_key: vec![1, 2], cipher_text: vec![3], cipher_text_nonce: vec![4], recipient_boxes: vec!["Box".into()], recipient_nonce: vec![5], recipient_keys: vec!["k1".into()] };
    let (p, e) = t.decrypt_payload(&req).unwrap();
    assert_eq!(p, PAYLOAD);
    assert_eq!(e.privacy_flag, PRIVACY_FLAG_STATE_VALIDATION);
    assert_eq!(String::from_utf8(last(&s, "/encodedpayload/decrypt").body).unwrap(), "{\"senderKey\":\"AQI=\",\"cipherText\":\"Aw==\",\"cipherTextNonce\":\"BA==\",\"recipientBoxes\":[\"Box\"],\"recipientNonce\":\"BQ==\",\"recipientKeys\":[\"k1\"]}\n");
}

#[test]
fn is_sender_and_participants() {
    let s = MockServer::start_tcp(|req| {
        if req.uri.ends_with("/isSender") {
            ServerResponse::ok("true")
        } else if req.uri.ends_with("/participants") {
            ServerResponse::ok("a,b,c")
        } else {
            ServerResponse::status(500)
        }
    });
    let t = new_tessera(&s, "4.0");
    assert!(t.is_sender(&arbitrary_hash()).unwrap());
    assert_eq!(t.get_participants(&arbitrary_hash()).unwrap(), vec!["a", "b", "c"]);
    let s2 = MockServer::start_tcp(|_| ServerResponse::ok("maybe"));
    let t2 = new_tessera(&s2, "4.0");
    assert_eq!(t2.is_sender(&arbitrary_hash()).unwrap_err().0, "strconv.ParseBool: parsing \"maybe\": invalid syntax");
    let s3 = MockServer::start_tcp(|_| ServerResponse::status(500));
    let t3 = new_tessera(&s3, "4.0");
    assert!(t3.is_sender(&arbitrary_hash()).unwrap_err().0.starts_with("non-200 status code"));
    assert!(t3.get_participants(&arbitrary_hash()).unwrap_err().0.starts_with("Non-200 status code"));
}

#[test]
fn json_errors_are_reported_like_go() {
    let s = MockServer::start_tcp(|_| ServerResponse::ok("not json"));
    let t = new_tessera(&s, "2.0.0");
    let err = t.send(PAYLOAD, FROM, &to(), &extra()).unwrap_err();
    assert!(err.0.starts_with("unable to decode response body for (method:POST,path:/send). Cause: "), "{}", err);
    let s = MockServer::start_tcp(|_| ServerResponse::status(400).with_header("X", "y"));
    let t = new_tessera(&s, "2.0.0");
    assert_eq!(t.send(PAYLOAD, FROM, &to(), &extra()).unwrap_err().0, "400 status: ");
    let s = MockServer::start_tcp(|_| ServerResponse::ok(r#"{"key":"!!!"}"#));
    let t = new_tessera(&s, "2.0.0");
    let err = t.send(PAYLOAD, FROM, &to(), &extra()).unwrap_err();
    assert!(err.0.starts_with("unable to decode encrypted payload hash: !!!. Cause: "), "{}", err);
    // connection refused
    let dead = {
        let s = MockServer::start_tcp(|_| ServerResponse::status(200));
        s.client()
    };
    let t = tessera::new(dead, b"2.0.0");
    let err = t.send(PAYLOAD, FROM, &to(), &extra()).unwrap_err();
    assert!(err.0.starts_with("unable to submit request (method:POST,path:/send). Cause: Post \"http://127.0.0.1:"), "{}", err);
    assert!(err.0.ends_with("connect: connection refused"), "{}", err);
}

// ---- version checker ----

fn check_parse_succeeds(v: &str, expected: version::Version) {
    let parsed = version::parse_version(v.as_bytes()).unwrap_or_else(|e| panic!("{}: {}", v, e));
    assert_eq!(version::compare_versions(parsed, expected), 0, "{}", v);
}

#[test]
fn parse_version() {
    check_parse_succeeds("0.10.6", [0, 10, 6]);
    check_parse_succeeds("0.10-SNAPSHOT", [0, 10, 0]);
    check_parse_succeeds("0.10.1-SNAPSHOT", [0, 10, 1]);
    check_parse_succeeds("0.10.0-SNAPSHOT", [0, 10, 0]);
    check_parse_succeeds("0.11.12+12234", [0, 11, 12]);
    check_parse_succeeds("0.11-SNAPSHOT", [0, 11, 0]);
    // leading zeros in version components
    check_parse_succeeds("000.0011-SNAPSHOT", [0, 11, 0]);
    check_parse_succeeds("01.012 SNAPSHOT", [1, 12, 0]);
    assert!(version::parse_version(b"garbage").is_err());
    assert!(version::parse_version(b"1.garbage").is_err());
    assert_eq!(version::parse_version(b"garbage").unwrap_err(), "input does not match the expected version pattern");
    assert_eq!(version::parse_version(b"99999999999999999999.1").unwrap_err(), "strconv.ParseUint: parsing \"99999999999999999999\": value out of range");
    // unanchored: the first match anywhere in the input
    check_parse_succeeds("v1.2.x 3.4.5", [3, 4, 5]);
    check_parse_succeeds("abc 7.8", [7, 8, 0]);
}

#[test]
fn versions_comparison() {
    let (v1, v2, v3, v4, v5) = ([1, 1, 1], [1, 1, 1], [2, 1, 1], [1, 2, 1], [1, 1, 2]);
    assert_eq!(0, version::compare_versions(v1, v2));
    assert_eq!(-1, version::compare_versions(v1, v3));
    assert_eq!(1, version::compare_versions(v3, v1));
    assert_eq!(-1, version::compare_versions(v1, v4));
    assert_eq!(1, version::compare_versions(v4, v1));
    assert_eq!(-1, version::compare_versions(v1, v5));
    assert_eq!(1, version::compare_versions(v5, v1));
}

#[test]
fn tessera_version_features() {
    let f = version::tessera_version_features;
    let res = f([2, 11, 12]);
    assert!(res.contains(&PRIVACY_ENHANCEMENTS) && res.contains(&MULTI_TENANCY));
    let res = f([0, 12, 0]);
    assert!(!res.contains(&PRIVACY_ENHANCEMENTS) && !res.contains(&MULTI_TENANCY));
    let res = f([0, 11, 15]);
    assert!(!res.contains(&PRIVACY_ENHANCEMENTS) && !res.contains(&MULTI_TENANCY));
    let res = f([2, 0, 0]);
    assert!(res.contains(&PRIVACY_ENHANCEMENTS) && !res.contains(&MULTI_TENANCY));
    let res = f([2, 1, 1]);
    assert!(res.contains(&PRIVACY_ENHANCEMENTS) && res.contains(&MULTI_TENANCY));
    let res = f([3, 0, 0]);
    assert!(res.contains(&PRIVACY_ENHANCEMENTS) && res.contains(&MULTI_TENANCY) && res.contains(&MULTIPLE_PRIVATE_STATES) && !res.contains(&MANDATORY_RECIPIENTS));
    let res = f([4, 0, 0]);
    assert!(res.contains(&PRIVACY_ENHANCEMENTS) && res.contains(&MULTI_TENANCY) && res.contains(&MULTIPLE_PRIVATE_STATES) && res.contains(&MANDATORY_RECIPIENTS));
    assert!(f(version::ZERO).is_empty());
}

// ---- version reader ----

fn api_version(handler: impl Fn(&ServerRequest) -> ServerResponse + Send + Sync + 'static) -> String {
    let s = MockServer::start_tcp(handler);
    version::retrieve_tessera_api_version(&s.client())
}

#[test]
fn version_api_404_not_found() {
    assert_eq!(api_version(|_| ServerResponse::status(404)), "1.0");
}

#[test]
fn version_api_garbage_data() {
    assert_eq!(api_version(|_| ServerResponse::ok("GARBAGE")), "1.0");
}

#[test]
fn version_api_empty_versions_array() {
    assert_eq!(api_version(|_| ServerResponse::ok("[]")), "1.0");
}

#[test]
fn version_api_invalid_version_item() {
    assert_eq!(api_version(|_| ServerResponse::ok("{\"versions\":[{\"version\":\"1.0\"},{}]}")), "1.0");
    assert_eq!(api_version(|_| ServerResponse::ok("[1,2]")), "1.0");
    assert_eq!(api_version(|_| ServerResponse::ok("[\"\",\"junk\"]")), "1.0");
}

#[test]
fn version_api_valid_version_in_wrong_order() {
    assert_eq!(api_version(|r| {
        assert_eq!(r.uri, "/version/api");
        ServerResponse::ok("[\"2.0\",\"1.0\"]")
    }), "2.0");
}

#[test]
fn version_api_valid_version() {
    assert_eq!(api_version(|_| ServerResponse::ok("[\"1.0\",\"2.0\"]")), "2.0");
}
