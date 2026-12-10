//! The Quorum security hooks of the node: a plugin manager that enables the `security`
//! interface supplies the authentication manager used by the HTTP and WebSocket servers.
mod common;

use async_trait::async_trait;
use common::*;
use quorum_node::plugin::{PluginManager, SECURITY_PLUGIN_INTERFACE_NAME};
use quorum_node::{Config, Error, Node};
use quorum_rpc::security::{AuthenticationManager, GrantedAuthority, PreAuthenticatedToken};
use quorum_rpc::stack::TlsConfigurationSource;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

struct TokenAuth {
    calls: AtomicUsize,
}

#[async_trait]
impl AuthenticationManager for TokenAuth {
    async fn authenticate(&self, token: &str) -> Result<PreAuthenticatedToken, quorum_rpc::Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if token == "Bearer good" {
            Ok(PreAuthenticatedToken { raw_token: token.as_bytes().to_vec(), expired_at: Some(quorum_rpc::security::Timestamp { seconds: 4_102_444_800, nanos: 0 }), authorities: vec![GrantedAuthority { service: "web3".into(), method: "sha3".into(), raw: "rpc://web3_sha3".into() }, GrantedAuthority { service: "admin".into(), method: "nodeInfo".into(), raw: "rpc://admin_nodeInfo".into() }] })
        } else {
            Err(quorum_rpc::Error::Other("invalid token".into()))
        }
    }
    async fn is_enabled(&self) -> Result<bool, quorum_rpc::Error> {
        Ok(true)
    }
}

struct FakePlugins {
    auth: Arc<TokenAuth>,
    started: AtomicUsize,
    stopped: AtomicUsize,
}

impl PluginManager for FakePlugins {
    fn start(&self) -> Result<(), Error> {
        self.started.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn stop(&self) -> Result<(), Error> {
        self.stopped.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
    fn is_enabled(&self, name: &str) -> bool {
        name == SECURITY_PLUGIN_INTERFACE_NAME
    }
    fn plugins_info(&self) -> serde_json::Value {
        serde_json::json!({"baseDir": "/x", "security": {"name": "fake"}})
    }
    #[allow(clippy::type_complexity)]
    fn security_supports(&self) -> Result<(Option<Arc<dyn TlsConfigurationSource>>, Option<Arc<dyn AuthenticationManager>>), Error> {
        Ok((None, Some(self.auth.clone())))
    }
}

fn node_with_plugins() -> (Arc<Node>, Arc<FakePlugins>) {
    let mut c = Config::default();
    c.http_host = "127.0.0.1".into();
    c.http_modules = vec!["web3".into(), "admin".into()];
    c.ws_host = "127.0.0.1".into();
    c.ws_modules = vec!["web3".into()];
    c.enable_multitenancy = false;
    c.p2p.no_discovery = true;
    let node = Node::new(&c).unwrap();
    let pm = Arc::new(FakePlugins { auth: Arc::new(TokenAuth { calls: AtomicUsize::new(0) }), started: AtomicUsize::new(0), stopped: AtomicUsize::new(0) });
    node.set_plugin_manager(pm.clone());
    (node, pm)
}

const SHA3: &str = r#"{"jsonrpc":"2.0","id":1,"method":"web3_sha3","params":["0x68656c6c6f20776f726c64"]}"#;
const WANT: &str = "0x47173285a8d7341e5e972fc677286384f802f8ef42a5ec5f03bbfa254cb01fad";

#[test]
fn http_requests_need_a_token_accepted_by_the_plugin() {
    let (node, pm) = node_with_plugins();
    node.start().unwrap();
    assert_eq!(pm.started.load(Ordering::SeqCst), 1, "plugin manager is started before the endpoints");
    let url = format!("{}/", node.http_endpoint());
    let call = |auth: Option<&str>| {
        let mut h = vec![("content-type", "application/json")];
        if let Some(a) = auth {
            h.push(("authorization", a));
        }
        let r = block(http_request("POST", &url, &h, SHA3.as_bytes())).unwrap();
        serde_json::from_slice::<serde_json::Value>(&r.body).unwrap()
    };
    let none = call(None);
    assert!(none.get("result").is_none(), "unauthenticated call must be rejected: {}", none);
    assert!(none["error"]["message"].as_str().unwrap().contains("missing access token"), "{}", none);
    let bad = call(Some("Bearer bad"));
    assert!(bad.get("result").is_none() && bad["error"]["message"].as_str().unwrap().contains("invalid token"), "{}", bad);
    let good = call(Some("Bearer good"));
    assert_eq!(good["result"], WANT, "{}", good);
    // admin_nodeInfo reports what the plugin manager says
    let r = block(http_request("POST", &url, &[("content-type", "application/json"), ("authorization", "Bearer good")], br#"{"jsonrpc":"2.0","id":1,"method":"admin_nodeInfo"}"#)).unwrap();
    let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
    assert_eq!(v["result"]["plugins"]["security"]["name"], "fake", "{}", v);
    node.close().unwrap();
    assert_eq!(pm.stopped.load(Ordering::SeqCst), 1);
}

#[test]
fn websocket_calls_are_authenticated_too() {
    let (node, _pm) = node_with_plugins();
    node.start().unwrap();
    let ws = node.ws_endpoint();
    block(async {
        // no token: the connection opens but calls are rejected
        let c = quorum_rpc::dial(&ws).await.unwrap();
        let r: Result<String, _> = c.call("web3_sha3", ["0x68656c6c6f20776f726c64"]).await;
        let e = r.expect_err("unauthenticated websocket call must fail");
        assert!(e.to_string().contains("missing access token"), "{}", e);
        c.close().await;
        // with a token provider on the client the same call succeeds
        let ctx = quorum_rpc::Context::background().with_credentials_provider(Arc::new(|_ctx: &quorum_rpc::Context| Ok("Bearer good".to_string())));
        let c = quorum_rpc::dial_websocket(&ctx, &ws, "").await.unwrap();
        let r: Result<String, _> = c.call("web3_sha3", ["0x68656c6c6f20776f726c64"]).await;
        assert_eq!(r.expect("authenticated call"), WANT);
        c.close().await;
    });
    node.close().unwrap();
}
