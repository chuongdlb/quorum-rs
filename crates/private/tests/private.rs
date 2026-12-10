//! Port of `private/private_test.go` plus tests of the pieces of `private.go` the Go tests do
//! not reach (selection by `/upcheck` and `/version`, `FetchPrivateTransaction`).

use quorum_common::http as cfgmod;
use quorum_common::{base64, bytes_to_encrypted_payload_hash};
use quorum_private::engine::*;
use quorum_private::testutil::{MockServer, ServerResponse};
use quorum_private::*;
use std::collections::HashMap;

fn unix_server(handlers: HashMap<&'static str, ServerResponse>) -> MockServer {
    MockServer::start_unix(move |req| handlers.get(req.uri.as_str()).cloned().unwrap_or_else(|| ServerResponse::status(404)))
}

#[test]
fn from_environment_or_nil_when_no_config() {
    std::env::remove_var("QPTM_ARBITRARY_CONFIG_ENV_1");
    let cfg = from_environment_or_nil("QPTM_ARBITRARY_CONFIG_ENV_1").unwrap();
    assert_eq!(cfg.connection_type, cfgmod::NO_CONNECTION, "expected no instance to be set");
    // "ignore" is the same as unset
    std::env::set_var("QPTM_ARBITRARY_CONFIG_ENV_1B", "ignore");
    assert_eq!(from_environment_or_nil("QPTM_ARBITRARY_CONFIG_ENV_1B").unwrap().connection_type, cfgmod::NO_CONNECTION);
    std::env::set_var("QPTM_ARBITRARY_CONFIG_ENV_1B", "IGNORE");
    assert_eq!(from_environment_or_nil("QPTM_ARBITRARY_CONFIG_ENV_1B").unwrap().connection_type, cfgmod::NO_CONNECTION);
}

#[test]
fn from_environment_or_nil_when_using_unix_socket_with_constellation() {
    let server = unix_server(HashMap::from([("/upcheck", ServerResponse::ok(""))]));
    std::env::set_var("QPTM_ARBITRARY_CONFIG_ENV_2", server.socket_path().unwrap());
    let cfg = from_environment_or_nil("QPTM_ARBITRARY_CONFIG_ENV_2").unwrap();
    let p = new_private_tx_manager(&cfg).unwrap();
    assert!(p.is_constellation(), "expected Constellation to be used but found {}", p.name());
    assert!(is_quorum_privacy_enabled());
}

#[test]
fn from_environment_or_nil_when_using_unix_socket_with_tessera() {
    let server = unix_server(HashMap::from([("/upcheck", ServerResponse::ok("")), ("/version", ServerResponse::ok(""))]));
    std::env::set_var("QPTM_ARBITRARY_CONFIG_ENV_3", server.socket_path().unwrap());
    let cfg = from_environment_or_nil("QPTM_ARBITRARY_CONFIG_ENV_3").unwrap();
    let p = new_private_tx_manager(&cfg).unwrap();
    assert!(p.is_tessera(), "expected Tessera to be used but found {}", p.name());
    // /version/api is not served: API version 1.0 -> no feature
    assert!(!p.has_feature(PRIVACY_ENHANCEMENTS));
    let reqs = server.captured();
    assert_eq!(reqs.iter().map(|r| r.uri.as_str()).collect::<Vec<_>>(), vec!["/upcheck", "/version", "/version/api"]);
}

#[test]
fn tessera_selected_with_api_version_features() {
    let server = unix_server(HashMap::from([("/upcheck", ServerResponse::ok("")), ("/version", ServerResponse::ok("Tessera 24.1")), ("/version/api", ServerResponse::ok("[\"1.0\",\"2.1\",\"3.0\",\"4.0\"]"))]));
    let mut cfg = cfgmod::default_config();
    cfg.connection_type = cfgmod::UNIX_DOMAIN_SOCKET_CONNECTION.into();
    let sp = server.socket_path().unwrap();
    let (dir, file) = quorum_common::path::split(&sp);
    cfg.work_dir = dir.into();
    cfg.socket = file.into();
    let p = new_private_tx_manager(&cfg).unwrap();
    assert!(p.is_tessera());
    for f in [PRIVACY_ENHANCEMENTS, MULTI_TENANCY, MULTIPLE_PRIVATE_STATES, MANDATORY_RECIPIENTS] {
        assert!(p.has_feature(f), "{:?}", f);
    }
}

#[test]
fn not_ready_and_unreachable() {
    let server = unix_server(HashMap::from([("/upcheck", ServerResponse::status(500))]));
    std::env::set_var("QPTM_ARBITRARY_CONFIG_ENV_4", server.socket_path().unwrap());
    let cfg = from_environment_or_nil("QPTM_ARBITRARY_CONFIG_ENV_4").unwrap();
    let err = new_private_tx_manager(&cfg).err().unwrap();
    assert_eq!(err, "unable to connect to private tx manager due to: private transaction manager is not ready");
    drop(server);
    let err = new_private_tx_manager(&cfg).err().unwrap();
    assert!(err.starts_with("unable to connect to private tx manager due to: unable to submit request (method:GET,path:/upcheck). Cause: Get \"http+unix://c/upcheck\": dial unix "), "{}", err);
    assert!(err.ends_with("connect: no such file or directory"), "{}", err);
}

#[test]
fn no_connection_is_not_in_use() {
    let cfg = cfgmod::no_connection_config();
    let p = new_private_tx_manager(&cfg).unwrap();
    assert_eq!(p.name(), "NotInUse");
}

fn legacy_tx_json() -> String {
    // a private (v=37) legacy transaction as `json.Marshal(tx)` writes it
    r#"{"nonce":"0x1","gasPrice":"0x0","gas":"0x5208","to":"0x0000000000000000000000000000000000000020","value":"0x0","input":"0x01","v":"0x25","r":"0x1111111111111111111111111111111111111111111111111111111111111111","s":"0x2222222222222222222222222222222222222222222222222222222222222222","hash":"0x0000000000000000000000000000000000000000000000000000000000000000"}"#.to_string()
}

#[test]
fn fetch_private_transaction_with_tessera() {
    let hash = bytes_to_encrypted_payload_hash(b"fetch me");
    let body = legacy_tx_json();
    let h = hash.to_base64();
    let server = MockServer::start_tcp(move |req| {
        let path = req.uri.split('?').next().unwrap().to_string();
        if path.ends_with(&h.replace('/', "%2F")) || path.contains(&h) {
            ServerResponse::ok(serde_json::to_vec(&serde_json::json!({"payload": base64::encode_std(body.as_bytes()), "affectedContractTransactions": [], "execHash": "", "privacyFlag": 0, "managedParties": ["pk1"], "senderKey": "sk"})).unwrap())
        } else {
            ServerResponse::status(404)
        }
    });
    let ptm = quorum_private::tessera::new(server.client(), b"2.0.0");
    let (tx, parties, extra) = fetch_private_transaction_with_ptm(hash.bytes(), &ptm).unwrap().expect("found");
    assert_eq!(tx.nonce(), 1);
    assert_eq!(tx.gas(), 0x5208);
    assert_eq!(parties, vec!["pk1"]);
    assert_eq!(extra.sender, "sk");
    // not found -> Ok(None)
    let none = fetch_private_transaction_with_ptm(bytes_to_encrypted_payload_hash(b"other").bytes(), &ptm).unwrap();
    assert!(none.is_none());
    // not a participant when no PTM is in use
    assert!(fetch_private_transaction_with_ptm(hash.bytes(), &quorum_private::notinuse::PrivateTransactionManager).unwrap().is_none());
}

#[test]
fn fetch_private_transaction_bad_json() {
    let server = MockServer::start_tcp(|_| ServerResponse::ok(serde_json::to_vec(&serde_json::json!({"payload": base64::encode_std(b"not json"), "privacyFlag": 0})).unwrap()));
    let ptm = quorum_private::tessera::new(server.client(), b"2.0.0");
    let err = fetch_private_transaction_with_ptm(bytes_to_encrypted_payload_hash(b"x").bytes(), &ptm).unwrap_err();
    assert!(err.contains("invalid character"), "{}", err);
}

/// All tests of the process-global `P` and the VM hook live in one test.
#[test]
fn global_p_and_vm_fetcher() {
    set_p(None);
    assert!(p().is_none());
    // light client: caching proxy
    let cfg = cfgmod::no_connection_config();
    initialise_connection(&cfg, true).unwrap();
    assert!(p().unwrap().is_qlight());
    assert_eq!(p().unwrap().name(), "CachingP2PProxy");
    assert!(p().unwrap().as_has_rpc_client().is_some());
    // full node without PTM
    initialise_connection(&cfg, false).unwrap();
    assert_eq!(p().unwrap().name(), "NotInUse");
    // failure leaves P nil
    let mut bad = cfgmod::default_config();
    bad.connection_type = cfgmod::UNIX_DOMAIN_SOCKET_CONNECTION.into();
    bad.work_dir = "/nonexistent-dir".into();
    bad.socket = "x.ipc".into();
    assert!(initialise_connection(&bad, false).is_err());
    assert!(p().is_none());
    assert!(fetch_private_transaction(b"abc").is_err());

    // vm hook: with a tessera backed P the fetcher returns the transaction
    let hash = bytes_to_encrypted_payload_hash(b"vm hook");
    let body = legacy_tx_json();
    let server = MockServer::start_tcp(move |_| ServerResponse::ok(serde_json::to_vec(&serde_json::json!({"payload": base64::encode_std(body.as_bytes()), "privacyFlag": 0})).unwrap()));
    set_p(Some(std::sync::Arc::new(quorum_private::tessera::new(server.client(), b"2.0.0"))));
    install_vm_fetcher();
    let (tx, _, _) = fetch_private_transaction(hash.bytes()).unwrap().unwrap();
    assert_eq!(tx.nonce(), 1);
    set_p(None);
}
