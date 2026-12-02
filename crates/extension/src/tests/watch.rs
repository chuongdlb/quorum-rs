//! The watchers (`Start`/`Stop`) and the RPC surface (`svc.api()`): method names, argument
//! decoding, results and the proxy (QLight) path, through an in-process RPC server.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use quorum_common::Hash;
use quorum_ethapi::tx_api::ProxyClient;
use quorum_rpc::Server;
use quorum_types::Log;
use serde_json::{json, Value};

use super::mocks::*;
use super::service::*;
use crate::backend::{ApiBackendHelper, PrivacyService, ServiceConfig};
use crate::contract::*;
use crate::data_handler::{DataHandler, JsonFileDataHandler};
use crate::state_fetcher::StateFetcher;

fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(10), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn start_watches_three_events_per_psi_and_stop_unsubscribes() {
    let f = fixture("watch", true, None);
    seed_extension(&f);
    f.svc.start().unwrap();

    let subs = f.rec.subs.lock().unwrap().clone();
    // two PSIs (private, psi1), three subscriptions each, in the order of Go
    assert_eq!(subs.len(), 6);
    let topics: Vec<String> = subs.iter().map(|(q, _)| format!("{:?}", q.topics)).collect();
    let t = |h: &str| format!("{:?}", vec![vec![Hash::from_hex(h)]]);
    let expect = [NEW_CONTRACT_EXTENSION_CONTRACT_CREATED_TOPIC_HASH, EXTENSION_FINISHED_TOPIC_HASH, CAN_PERFORM_STATE_SHARE_TOPIC_HASH];
    for (i, topic) in topics.iter().enumerate() {
        assert_eq!(*topic, t(expect[i % 3]), "subscription {i}");
    }
    for (q, _) in &subs {
        assert!(q.addresses.is_empty() && q.from_block.is_none() && q.to_block.is_none());
    }

    // a delivered log reaches its handler: the finished extension is forgotten
    assert_eq!(f.svc.psi_contracts.lock().unwrap()[&psi("private")].len(), 1);
    subs[1].1.send(Log { address: a("0x9ccd1e1089c79fe1cca81601fc9ccfa24f77eb58"), ..Default::default() }).unwrap();
    wait_for("the finished handler", || f.svc.psi_contracts.lock().unwrap()[&psi("private")].is_empty());

    // stop: all the watchers end and unsubscribe
    f.svc.stop();
    wait_for("the unsubscriptions", || f.rec.unsubscribed.load(Ordering::SeqCst) == 6);
}

struct MockProxy {
    calls: Mutex<Vec<(String, Vec<Value>)>>,
}

impl ProxyClient for MockProxy {
    fn call(&self, method: &str, args: Vec<Value>) -> Result<Value, quorum_ethapi::backend::ApiError> {
        self.calls.lock().unwrap().push((method.to_string(), args));
        Ok(json!("0xproxied"))
    }
}

fn service_with(f: &Fixture, proxy: Option<Arc<dyn ProxyClient>>) -> Arc<PrivacyService> {
    let psm = Arc::new(quorum_core::mps::PrivateStateMetadata::new(psi("private"), "", "", quorum_core::mps::PrivateStateType::Resident, vec![]));
    let helper: Arc<dyn ApiBackendHelper> = Arc::new(MockHelper { psmr: Arc::new(MockPsmr::resolving(psm)), privacy_marker: false, multitenant: false, proxy });
    // the new service loads what the fixture's service tracks
    JsonFileDataHandler::new(&f.dir).save(&f.svc.psi_contracts.lock().unwrap()).unwrap();
    PrivacyService::new(ServiceConfig {
        ptm: f.ptm.clone(),
        connector: f.node.clone(),
        account_manager: account_manager(vec![Arc::new(MockWallet { contains: true })]),
        data_handler: Arc::new(JsonFileDataHandler::new(&f.dir)),
        state_fetcher: f.svc.state_fetcher.clone(),
        api_backend_helper: helper,
        chain_config: Arc::new(quorum_params::ChainConfig::default()),
        admin_checker: None,
    })
    .unwrap()
}

async fn client(svc: &Arc<PrivacyService>) -> quorum_rpc::Client {
    let server = Arc::new(Server::new());
    server.register_api(&svc.api()).unwrap();
    server.dial_inproc().await
}

fn rpc_err(e: quorum_rpc::Error) -> String {
    e.to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_methods_arguments_and_results() {
    let f = fixture("rpc", true, Some(true));
    seed_extension(&f);
    let c = client(&f.svc).await;

    // activeExtensionContracts: the JSON of Go's ExtensionContract
    let list: Value = c.call("quorumExtension_activeExtensionContracts", Vec::<Value>::new()).await.unwrap();
    assert_eq!(
        list,
        json!([{
            "contractExtended": "0x3333333333333333333333333333333333333333",
            "initiator": "0x1111111111111111111111111111111111111111",
            "recipient": "0xdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef",
            "managementContractAddress": "0x9ccd1e1089c79fe1cca81601fc9ccfa24f77eb58",
            "recipientPtmKey": "QfeDAys9MPDs2XHExtc84jKGHxZg/aj52DTh0vtA3Xc=",
            "creationData": quorum_common::base64::encode_std(&[0xab; 64]),
        }])
    );

    // getExtensionStatus
    let st: String = c.call("quorumExtension_getExtensionStatus", ["0x9ccd1e1089c79fe1cca81601fc9ccfa24f77eb58"]).await.unwrap();
    assert_eq!(st, "ACTIVE");

    // approveExtension: [address, vote, SendTxArgs] -> the transaction hash
    let txa = json!({"from": "0x1111111111111111111111111111111111111111", "privateFrom": "pf", "privateFor": ["k1"]});
    let h: String = c.call("quorumExtension_approveExtension", json!(["0x9ccd1e1089c79fe1cca81601fc9ccfa24f77eb58", true, txa])).await.unwrap();
    let sent = f.rec.sent.lock().unwrap().clone();
    assert_eq!(h, format!("0x{}", hex::encode(sent[0].0.hash().0)));
    assert_eq!(last_prepared(&f).0, ContractExtender::calldata_do_vote(true, &f.ptm.send_hash.lock().unwrap().hex()));

    // generateExtensionApprovalUuid: [address, signer, SendTxArgs]
    let u: String = c.call("quorumExtension_generateExtensionApprovalUuid", json!(["0x9ccd1e1089c79fe1cca81601fc9ccfa24f77eb58", "0x1111111111111111111111111111111111111111", txa])).await.unwrap();
    assert_eq!(u, f.ptm.send_hash.lock().unwrap().hex());

    // cancelExtension by a non creator: the error text is Go's
    let bad = json!({"from": "0xdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef", "privateFrom": "pf", "privateFor": ["k1"]});
    let e = c.call::<String, _>("quorumExtension_cancelExtension", json!(["0x9ccd1e1089c79fe1cca81601fc9ccfa24f77eb58", bad])).await.unwrap_err();
    assert!(rpc_err(e).contains("account is not the creator of this extension request"));

    // extendContract: [toExtend, key, recipient, SendTxArgs]
    let h: String = c
        .call("quorumExtension_extendContract", json!(["0x2222222222222222222222222222222222222222", NEW_KEY, "0xdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef", {"from": "0x1111111111111111111111111111111111111111", "privateFrom": "pf", "privateFor": []}]))
        .await
        .unwrap();
    assert_eq!(h, format!("0x{}", hex::encode(f.rec.sent.lock().unwrap().last().unwrap().0.hash().0)));

    // unknown method, wrong arguments
    let e = c.call::<Value, _>("quorumExtension_nope", Vec::<Value>::new()).await.unwrap_err();
    assert!(rpc_err(e).contains("does not exist"));
    let e = c.call::<String, _>("quorumExtension_getExtensionStatus", Vec::<Value>::new()).await.unwrap_err();
    assert!(rpc_err(e).contains("missing value for required argument 0"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_proxy_forwards_the_signing_calls_and_keeps_the_local_ones() {
    let f = fixture("rpc-proxy", true, Some(true));
    seed_extension(&f);
    let proxy = Arc::new(MockProxy { calls: Mutex::new(Vec::new()) });
    let svc = service_with(&f, Some(proxy.clone()));
    let c = client(&svc).await;
    let txa = json!({"from": "0x1111111111111111111111111111111111111111", "privateFrom": "pf", "privateFor": ["k1"]});

    for (method, args) in [
        ("quorumExtension_approveExtension", json!(["0x9ccd1e1089c79fe1cca81601fc9ccfa24f77eb58", true, txa])),
        ("quorumExtension_cancelExtension", json!(["0x9ccd1e1089c79fe1cca81601fc9ccfa24f77eb58", txa])),
        ("quorumExtension_extendContract", json!(["0x2222222222222222222222222222222222222222", NEW_KEY, "0xdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef", txa])),
        ("quorumExtension_generateExtensionApprovalUuid", json!(["0x9ccd1e1089c79fe1cca81601fc9ccfa24f77eb58", "0x1111111111111111111111111111111111111111", txa])),
    ] {
        let r: String = c.call(method, args).await.unwrap();
        assert_eq!(r, "0xproxied", "{method}");
    }
    let calls = proxy.calls.lock().unwrap().clone();
    assert_eq!(calls.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), ["quorumExtension_approveExtension", "quorumExtension_cancelExtension", "quorumExtension_extendContract", "quorumExtension_generateExtensionApprovalUuid"]);
    // the arguments as Go marshals them: lowercase addresses, then the SendTxArgs
    assert_eq!(calls[0].1[0], json!("0x9ccd1e1089c79fe1cca81601fc9ccfa24f77eb58"));
    assert_eq!(calls[0].1[1], json!(true));
    assert_eq!(calls[0].1[2]["from"], json!("0x1111111111111111111111111111111111111111"));
    assert_eq!(calls[0].1[2]["privateFor"], json!(["k1"]));
    assert_eq!(calls[0].1[2]["privateFrom"], json!("pf"));
    assert_eq!(calls[2].1[1], json!(NEW_KEY));
    // nothing was sent from this node
    assert!(f.rec.sent.lock().unwrap().is_empty());

    // the read methods stay local
    let list: Value = c.call("quorumExtension_activeExtensionContracts", Vec::<Value>::new()).await.unwrap();
    assert_eq!(list.as_array().unwrap().len(), 1);
    let st: String = c.call("quorumExtension_getExtensionStatus", ["0x9ccd1e1089c79fe1cca81601fc9ccfa24f77eb58"]).await.unwrap();
    assert_eq!(st, "ACTIVE");

    // a light node does not handle the events
    let (log, _, _) = creation_log_for(&f);
    svc.on_new_contract(&psi("private"), log);
    assert!(f.rec.sent.lock().unwrap().is_empty());
}

fn creation_log_for(f: &Fixture) -> (Log, quorum_types::Transaction, quorum_common::Address) {
    super::service::creation_log(f, "0x3333333333333333333333333333333333333333")
}

#[allow(dead_code)]
fn unused(_: StateFetcher) {}
