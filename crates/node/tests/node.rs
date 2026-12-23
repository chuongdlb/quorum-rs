//! Port of `node/node_test.go`, `node/api_test.go`, `node/config_test.go` and the node-level
//! parts of `node/node_example_test.go`.
mod common;

use common::*;
use quorum_ethdb::KeyValueWriter;
use quorum_node::config::{default_ipc_endpoint, PERMISSION_MODEL_CONFIG};
use quorum_node::plugin::Settings;
use quorum_node::{Config, Error, Lifecycle, Node};
use quorum_node::api::PrivateAdminApi;
use quorum_p2p::protocol::Protocol;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

fn test_node_config() -> Config {
    let mut c = Config::default();
    c.name = "test node".into();
    c.p2p.private_key = Some(quorum_crypto::generate_key());
    c
}

fn noop_run() -> quorum_p2p::protocol::RunFn {
    Arc::new(|_p, _rw| Box::pin(async { Ok(()) }))
}

// ---- config_test.go ----

#[test]
fn datadir_creation() {
    // Create a temporary data dir and check that it can be used by a node
    let dir = TempDir::new("");
    let mut c = Config::default();
    c.data_dir = dir.path();
    let node = Node::new(&c).expect("failed to create stack with existing datadir");
    node.close().expect("failed to close node");
    // Generate a long non-existing datadir path and check that it gets created by a node
    let deep = dir.0.join("a/b/c/d/e/f");
    c.data_dir = deep.to_string_lossy().into_owned();
    let node = Node::new(&c).expect("failed to create stack with creatable datadir");
    node.close().expect("failed to close node");
    assert!(std::fs::metadata(&deep).is_ok(), "freshly created datadir not accessible");
    // Verify that an impossible datadir fails creation
    let file = dir.0.join("afile");
    std::fs::write(&file, b"").unwrap();
    c.data_dir = file.join("invalid/path").to_string_lossy().into_owned();
    assert!(Node::new(&c).is_err(), "protocol stack created with an invalid datadir");
}

#[test]
fn ipc_path_resolution() {
    let tmp = std::env::temp_dir();
    let tests: Vec<(&str, &str, String)> = vec![
        ("", "", String::new()),
        ("data", "", String::new()),
        ("", "geth.ipc", tmp.join("geth.ipc").to_string_lossy().into_owned()),
        ("data", "geth.ipc", "data/geth.ipc".into()),
        ("data", "./geth.ipc", "./geth.ipc".into()),
        ("data", "/geth.ipc", "/geth.ipc".into()),
    ];
    for (i, (data_dir, ipc_path, want)) in tests.into_iter().enumerate() {
        let mut c = Config::default();
        c.data_dir = data_dir.into();
        c.ipc_path = ipc_path.into();
        assert_eq!(c.ipc_endpoint(), want, "test {}: IPC endpoint mismatch", i);
    }
}

#[test]
fn node_key_persistency() {
    // Create a temporary folder and make sure no key is present
    let dir = TempDir::new("node-test");
    let keyfile = dir.0.join("unit-test").join("nodekey");

    // Configure a node with a preset key and ensure it's not persisted
    let key = quorum_crypto::generate_key();
    let mut config = Config::default();
    config.name = "unit-test".into();
    config.data_dir = dir.path();
    config.p2p.private_key = Some(key);
    config.node_key();
    assert!(std::fs::metadata(&keyfile).is_err(), "one-shot node key persisted to data directory");

    // Configure a node with no preset key and ensure it is persisted this time
    let mut config = Config::default();
    config.name = "unit-test".into();
    config.data_dir = dir.path();
    config.node_key();
    assert!(std::fs::metadata(&keyfile).is_ok(), "node key not persisted to data directory");
    quorum_crypto::load_ecdsa(&keyfile).expect("failed to load freshly persisted node key");
    let blob1 = std::fs::read(&keyfile).unwrap();

    // Configure a new node and ensure the previously persisted key is loaded
    config.node_key();
    let blob2 = std::fs::read(&keyfile).unwrap();
    assert_eq!(blob1, blob2, "persisted node key mismatch");

    // Configure ephemeral node and ensure no key is dumped locally
    let mut config = Config::default();
    config.name = "unit-test".into();
    config.node_key();
    assert!(std::fs::metadata(Path::new(".").join("unit-test").join("nodekey")).is_err(), "ephemeral node key persisted to disk");
}

#[test]
fn config_resolve_plugin_base_dir_when_plugin_feature_is_disabled() {
    let mut c = Config::default();
    assert!(c.resolve_plugin_base_dir().is_ok());
}

#[test]
fn config_resolve_plugin_base_dir_when_base_dir_does_not_exist() {
    let base = std::env::temp_dir().join(format!("foo-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let mut c = Config::default();
    c.plugins = Some(Settings { base_dir: base.to_string_lossy().into_owned(), ..Default::default() });
    c.resolve_plugin_base_dir().unwrap();
    assert!(quorum_common::path::file_exist(&base.to_string_lossy()));
    assert!(Path::new(&c.plugins.as_ref().unwrap().base_dir).is_absolute());
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn config_resolve_plugin_base_dir_when_base_dir_exists() {
    let base = TempDir::new("q-");
    let mut c = Config::default();
    c.plugins = Some(Settings { base_dir: base.path(), ..Default::default() });
    c.resolve_plugin_base_dir().unwrap();
    assert!(Path::new(&c.plugins.as_ref().unwrap().base_dir).is_absolute());
}

#[test]
fn config_is_permission_enabled_when_typical() {
    let tmp = TempDir::new("q-");
    std::fs::write(tmp.0.join(PERMISSION_MODEL_CONFIG), b"foo").unwrap();
    let mut c = Config::default();
    c.enable_node_permission = true;
    c.data_dir = tmp.path();
    assert!(c.is_permission_enabled());
}

#[test]
fn config_is_permission_enabled_when_permissioned_flag_is_false() {
    let c = Config::default();
    assert!(!c.is_permission_enabled());
}

#[test]
fn config_is_permission_enabled_when_permission_config_is_not_available() {
    let mut c = Config::default();
    c.enable_node_permission = true;
    c.data_dir = std::env::temp_dir().to_string_lossy().into_owned();
    assert!(!c.is_permission_enabled());
}

// ---- node_test.go ----

#[test]
fn node_close_multiple_times() {
    let stack = Node::new(&test_node_config()).unwrap();
    let _ = stack.close();
    // Ensure that a stopped node can be stopped again
    for i in 0..3 {
        match stack.close() {
            Err(Error::NodeStopped) => {}
            other => panic!("iter {}: stop failure mismatch: have {:?}, want ErrNodeStopped", i, other),
        }
    }
}

#[test]
fn node_start_multiple_times() {
    let stack = Node::new(&test_node_config()).unwrap();
    // Ensure that a node can be successfully started, but only once
    stack.start().expect("failed to start node");
    match stack.start() {
        Err(Error::NodeRunning) => {}
        other => panic!("start failure mismatch: have {:?}, want ErrNodeRunning", other),
    }
    // Ensure that a node can be stopped, but only once
    stack.close().expect("failed to stop node");
    match stack.close() {
        Err(Error::NodeStopped) => {}
        other => panic!("stop failure mismatch: have {:?}, want ErrNodeStopped", other),
    }
}

/// Tests that if the data dir is already in use, an appropriate error is returned.
#[test]
fn node_used_data_dir() {
    let dir = TempDir::new("");
    let mut c = Config::default();
    c.data_dir = dir.path();
    let original = Node::new(&c).expect("failed to create original protocol stack");
    original.start().expect("failed to start original protocol stack");
    match Node::new(&c) {
        Err(Error::DatadirUsed) => {}
        Err(e) => panic!("duplicate datadir failure mismatch: have {}, want ErrDatadirUsed", e),
        Ok(_) => panic!("duplicate datadir accepted"),
    }
    original.close().unwrap();
}

#[test]
fn lifecycle_registry_successful() {
    let stack = Node::new(&test_node_config()).unwrap();
    let noop: Arc<dyn Lifecycle> = Arc::new(Noop);
    stack.register_lifecycle(noop.clone());
    assert!(stack.has_lifecycle(&noop), "lifecycle was not properly registered on the node");
    stack.close().unwrap();
}

#[test]
fn register_protocols() {
    let stack = Node::new(&test_node_config()).unwrap();
    let protocols = vec![Protocol::new("test1", 1, 0, noop_run()), Protocol::new("test2", 2, 0, noop_run())];
    stack.register_protocols(protocols.clone());
    let apis = vec![
        quorum_rpc::Api { namespace: "admin".into(), version: "1.0".into(), service: quorum_rpc::Service::new(), public: false },
        quorum_rpc::Api { namespace: "debug".into(), version: "1.0".into(), service: quorum_rpc::Service::new(), public: true },
        quorum_rpc::Api { namespace: "net".into(), version: "1.0".into(), service: quorum_rpc::Service::new(), public: true },
    ];
    stack.register_apis(apis.clone());
    let have: Vec<(String, u64)> = stack.server().config().protocols.iter().map(|p| (p.name.clone(), p.version)).collect();
    for p in &protocols {
        assert!(have.contains(&(p.name.clone(), p.version)), "protocol {} was not successfully registered", p.name);
    }
    let have_apis = stack.registered_apis();
    for a in &apis {
        assert!(have_apis.iter().any(|h| h.namespace == a.namespace && h.version == a.version && h.public == a.public), "api {} was not successfully registered", a.namespace);
    }
    stack.close().unwrap();
}

/// This test checks that open databases are closed with node.
#[test]
fn node_close_closes_db() {
    let stack = Node::new(&test_node_config()).unwrap();
    let db = stack.open_database("mydb", 0, 0, "", false).expect("can't open DB");
    db.put(&[], &[]).expect("can't Put on open DB");
    let _ = stack.close();
    assert!(db.put(&[], &[]).is_err(), "Put succeeded after node is closed");
}

/// This test checks that OpenDatabase can be used from within a Lifecycle Start method.
#[test]
fn node_open_database_from_lifecycle_start() {
    let stack = Node::new(&test_node_config()).unwrap();
    let db: Arc<Mutex<Option<Arc<dyn quorum_ethdb::Database>>>> = Default::default();
    let mut svc = InstrumentedService::new();
    let (s2, d2) = (stack.clone(), db.clone());
    svc.start_hook = Some(Box::new(move || {
        let d = s2.open_database("mydb", 0, 0, "", false).expect("can't open DB");
        *d2.lock().unwrap() = Some(d);
    }));
    let d3 = db.clone();
    svc.stop_hook = Some(Box::new(move || {
        let _ = d3.lock().unwrap().as_ref().unwrap().close();
    }));
    stack.register_lifecycle(Arc::new(svc));
    let _ = stack.start();
    let _ = stack.close();
}

/// This test checks that OpenDatabase can be used from within a Lifecycle Stop method.
#[test]
fn node_open_database_from_lifecycle_stop() {
    let stack = Node::new(&test_node_config()).unwrap();
    let mut svc = InstrumentedService::new();
    let s2 = stack.clone();
    svc.stop_hook = Some(Box::new(move || {
        let d = s2.open_database("mydb", 0, 0, "", false).expect("can't open DB");
        let _ = d.close();
    }));
    stack.register_lifecycle(Arc::new(svc));
    let _ = stack.start();
    let _ = stack.close();
}

type Flags = Arc<Mutex<std::collections::BTreeMap<&'static str, bool>>>;

fn abc_lifecycles(started: &Flags, stopped: &Flags) -> Vec<(&'static str, Arc<InstrumentedService>)> {
    ["A", "B", "C"]
        .into_iter()
        .map(|id| {
            let (s1, s2) = (started.clone(), stopped.clone());
            let mut svc = InstrumentedService::new();
            svc.start_hook = Some(Box::new(move || {
                s1.lock().unwrap().insert(id, true);
            }));
            svc.stop_hook = Some(Box::new(move || {
                s2.lock().unwrap().insert(id, true);
            }));
            (id, Arc::new(svc))
        })
        .collect()
}

fn flag(m: &Flags, id: &str) -> bool {
    m.lock().unwrap().get(id).copied().unwrap_or(false)
}

/// Tests that registered Lifecycles get started and stopped correctly.
#[test]
fn lifecycle_life_cycle() {
    let stack = Node::new(&test_node_config()).unwrap();
    let (started, stopped): (Flags, Flags) = Default::default();
    let lifecycles = abc_lifecycles(&started, &stopped);
    for (_, l) in &lifecycles {
        stack.register_lifecycle(l.clone());
    }
    stack.start().expect("failed to start protocol stack");
    for (id, _) in &lifecycles {
        assert!(flag(&started, id), "service {}: freshly started service not running", id);
        assert!(!flag(&stopped, id), "service {}: freshly started service already stopped", id);
    }
    stack.close().expect("failed to stop protocol stack");
    for (id, _) in &lifecycles {
        assert!(flag(&stopped, id), "service {}: freshly terminated service still running", id);
    }
}

/// Tests that if a Lifecycle fails to start, all others started before it will be shut down.
#[test]
fn lifecycle_startup_error() {
    let stack = Node::new(&test_node_config()).unwrap();
    let (started, stopped): (Flags, Flags) = Default::default();
    let lifecycles = abc_lifecycles(&started, &stopped);
    for (_, l) in &lifecycles {
        stack.register_lifecycle(l.clone());
    }
    // Register a service that fails to construct itself
    let mut failer = InstrumentedService::new();
    failer.start = Some("fail".into());
    stack.register_lifecycle(Arc::new(failer));
    // Start the protocol stack and ensure all started services stop
    match stack.start() {
        Err(e) => assert_eq!(e.to_string(), "fail"),
        Ok(()) => panic!("stack startup failure mismatch: have nil, want fail"),
    }
    for (id, _) in &lifecycles {
        assert!(!flag(&started, id) || flag(&stopped, id), "service {}: started but not stopped", id);
    }
}

/// Tests that even if a registered Lifecycle fails to shut down cleanly, it does not influence
/// the rest of the shutdown invocations.
#[test]
fn lifecycle_termination_guarantee() {
    let stack = Node::new(&test_node_config()).unwrap();
    let (started, stopped): (Flags, Flags) = Default::default();
    let lifecycles = abc_lifecycles(&started, &stopped);
    for (_, l) in &lifecycles {
        stack.register_lifecycle(l.clone());
    }
    // Register a service that fails to shut down cleanly
    let mut failer = InstrumentedService::new();
    failer.stop = Some("fail".into());
    stack.register_lifecycle(Arc::new(failer));
    stack.start().expect("failed to start protocol stack");
    for (id, _) in &lifecycles {
        assert!(flag(&started, id), "service {}: service not running", id);
        assert!(!flag(&stopped, id), "service {}: service already stopped", id);
    }
    // Stop the stack, verify failure and check all terminations
    match stack.close() {
        Err(Error::Stop(e)) => {
            assert_eq!(e.services.get("*node.InstrumentedService").map(|s| s.as_str()), Some("fail"));
            assert_eq!(e.services.len(), 1, "failure count mismatch");
        }
        other => panic!("termination failure mismatch: have {:?}, want StopError", other),
    }
    for (id, _) in &lifecycles {
        assert!(flag(&stopped, id), "service {}: service not terminated", id);
    }
}

fn create_node(http_port: i64, ws_port: i64) -> Arc<Node> {
    let mut c = Config::default();
    c.http_host = "127.0.0.1".into();
    c.http_port = http_port;
    c.ws_host = "127.0.0.1".into();
    c.ws_port = ws_port;
    Node::new(&c).expect("could not create a new node")
}

fn start_http(http_port: i64, ws_port: i64) -> Arc<Node> {
    let node = create_node(http_port, ws_port);
    node.start().expect("could not start http service on node");
    node
}

fn ok_handler() -> quorum_rpc::websocket::HttpHandler {
    Arc::new(|_req| Box::pin(async { http::Response::new(bytes_of("success")) }))
}

fn bytes_of(s: &str) -> bytes::Bytes {
    bytes::Bytes::copy_from_slice(s.as_bytes())
}

/// Tests whether a handler can be successfully mounted on the canonical HTTP server on the
/// given prefix.
#[test]
fn register_handler_successful() {
    let port = free_port();
    let node = create_node(port as i64, free_port() as i64);
    node.register_handler("test", "/test", ok_handler());
    node.start().expect("could not start node");
    let resp = block(http_request("GET", &format!("http://127.0.0.1:{}/test", port), &[], b"")).unwrap();
    assert_eq!(String::from_utf8_lossy(&resp.body), "success");
    node.close().unwrap();
}

/// Tests that the given handler is silently accepted even though no HTTP server is enabled
/// for RPC (the Go test only checks that registration does not fail).
#[test]
fn register_handler_unsuccessful() {
    let node = Node::new(&quorum_node::default_config()).expect("could not create new node");
    node.register_handler("test", "/test", ok_handler());
    node.close().unwrap();
}

fn free_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

#[test]
fn websocket_http_on_same_port_websocket_request() {
    let node = start_http(0, 0);
    let ws = node.http_endpoint().replacen("http://", "ws://", 1);
    assert_eq!(node.ws_endpoint(), ws, "endpoints should be the same");
    assert!(block(check_rpc(&ws)), "ws request failed");
    assert!(block(check_rpc(&node.http_endpoint())), "http request failed");
    node.close().unwrap();
}

#[test]
fn websocket_http_on_separate_port_ws_request() {
    let port = free_port();
    let node = start_http(0, port as i64);
    let ws_on_http = node.http_endpoint().replacen("http://", "ws://", 1);
    let ws = format!("ws://127.0.0.1:{}", port);
    assert_ne!(node.ws_endpoint(), ws_on_http, "endpoints should not be the same");
    assert_eq!(node.ws_endpoint(), ws, "ws endpoint is incorrect");
    assert!(block(check_rpc(&ws)), "ws request failed");
    assert!(block(check_rpc(&node.http_endpoint())), "http request failed");
    node.close().unwrap();
}

#[test]
fn node_rpc_prefix() {
    struct T {
        http_prefix: &'static str,
        ws_prefix: &'static str,
        want_http: &'static [&'static str],
        want_no_http: &'static [&'static str],
        want_ws: &'static [&'static str],
        want_no_ws: &'static [&'static str],
    }
    let tests = [
        T { http_prefix: "", ws_prefix: "", want_http: &["/", "/?p=1"], want_no_http: &["/test", "/test?p=1"], want_ws: &["/", "/?p=1"], want_no_ws: &["/test", "/test?p=1"] },
        T {
            http_prefix: "/testprefix",
            ws_prefix: "",
            want_http: &["/testprefix", "/testprefix?p=1", "/testprefix/x", "/testprefix/x?p=1"],
            want_no_http: &["/", "/?p=1", "/test", "/test?p=1"],
            want_ws: &["/", "/?p=1"],
            want_no_ws: &["/testprefix", "/testprefix?p=1", "/test", "/test?p=1"],
        },
        T {
            http_prefix: "",
            ws_prefix: "/testprefix",
            want_http: &["/", "/?p=1"],
            want_no_http: &["/testprefix", "/testprefix?p=1", "/test", "/test?p=1"],
            want_ws: &["/testprefix", "/testprefix?p=1", "/testprefix/x", "/testprefix/x?p=1"],
            want_no_ws: &["/", "/?p=1", "/test", "/test?p=1"],
        },
        T {
            http_prefix: "/testprefix",
            ws_prefix: "/testprefix",
            want_http: &["/testprefix", "/testprefix?p=1", "/testprefix/x", "/testprefix/x?p=1"],
            want_no_http: &["/", "/?p=1", "/test", "/test?p=1"],
            want_ws: &["/testprefix", "/testprefix?p=1", "/testprefix/x", "/testprefix/x?p=1"],
            want_no_ws: &["/", "/?p=1", "/test", "/test?p=1"],
        },
    ];
    for t in tests {
        let mut cfg = Config::default();
        cfg.http_host = "127.0.0.1".into();
        cfg.http_path_prefix = t.http_prefix.into();
        cfg.ws_host = "127.0.0.1".into();
        cfg.ws_path_prefix = t.ws_prefix.into();
        let node = Node::new(&cfg).expect("can't create node");
        node.start().expect("can't start node");
        let addr = node.http_endpoint().replacen("http://", "", 1);
        let (http_base, ws_base) = (format!("http://{}", addr), format!("ws://{}", addr));
        let name = format!("http={} ws={}", t.http_prefix, t.ws_prefix);
        assert_eq!(node.ws_endpoint(), format!("{}{}", ws_base, t.ws_prefix), "{}: node has wrong WSEndpoint", name);
        for p in t.want_http {
            assert_eq!(block(rpc_request(&format!("{}{}", http_base, p), &[])).status, 200, "{}: {}: bad status code, want 200", name, p);
        }
        for p in t.want_no_http {
            assert_eq!(block(rpc_request(&format!("{}{}", http_base, p), &[])).status, 404, "{}: {}: bad status code, want 404", name, p);
        }
        for p in t.want_ws {
            block(ws_request(&format!("{}{}", ws_base, p), "")).unwrap_or_else(|e| panic!("{}: {}: WebSocket connection failed: {}", name, p, e));
        }
        for p in t.want_no_ws {
            assert!(block(ws_request(&format!("{}{}", ws_base, p), "")).is_err(), "{}: {}: WebSocket connection succeeded for path in wantNoWS", name, p);
        }
        node.close().unwrap();
    }
}

// ---- api_test.go ----

#[test]
fn start_rpc() {
    type Hook = Box<dyn Fn(&Arc<Node>, &PrivateAdminApi)>;
    struct T {
        name: &'static str,
        cfg: Config,
        f: Option<Hook>,
        want_reachable: bool,
        want_handlers: bool,
        want_rpc: bool,
        want_ws: bool,
    }
    let cfg = |http: &str, ws: &str| {
        let mut c = Config::default();
        c.http_host = http.into();
        c.ws_host = ws.into();
        c
    };
    let sp = |s: &str| Some(s.to_string());
    let tests: Vec<T> = vec![
        T { name: "all off", cfg: cfg("", ""), f: None, want_reachable: false, want_handlers: false, want_rpc: false, want_ws: false },
        T { name: "rpc enabled through config", cfg: cfg("127.0.0.1", ""), f: None, want_reachable: true, want_handlers: true, want_rpc: true, want_ws: false },
        T {
            name: "rpc enabled through API",
            cfg: cfg("", ""),
            f: Some(Box::new(move |_n, api| {
                block(api.start_http(Some("127.0.0.1".into()), Some(0), None, None, None)).unwrap();
            })),
            want_reachable: true,
            want_handlers: true,
            want_rpc: true,
            want_ws: false,
        },
        T {
            name: "rpc start again after failure",
            cfg: cfg("", ""),
            f: Some(Box::new(|_n, api| {
                // Listen on a random port.
                let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                let port = listener.local_addr().unwrap().port() as isize;
                // Now try to start RPC on that port. This should fail.
                assert!(block(api.start_http(Some("127.0.0.1".into()), Some(port), None, None, None)).is_err(), "StartHTTP should have failed on port {}", port);
                // Try again after unblocking the port. It should work this time.
                drop(listener);
                block(api.start_http(Some("127.0.0.1".into()), Some(port), None, None, None)).unwrap();
            })),
            want_reachable: true,
            want_handlers: true,
            want_rpc: true,
            want_ws: false,
        },
        T {
            name: "rpc stopped through API",
            cfg: cfg("127.0.0.1", ""),
            f: Some(Box::new(|_n, api| {
                block(api.stop_http()).unwrap();
            })),
            want_reachable: false,
            want_handlers: false,
            want_rpc: false,
            want_ws: false,
        },
        T {
            name: "rpc stopped twice",
            cfg: cfg("127.0.0.1", ""),
            f: Some(Box::new(|_n, api| {
                block(api.stop_http()).unwrap();
                block(api.stop_http()).unwrap();
            })),
            want_reachable: false,
            want_handlers: false,
            want_rpc: false,
            want_ws: false,
        },
        T { name: "ws enabled through config", cfg: cfg("", "127.0.0.1"), f: None, want_reachable: true, want_handlers: false, want_rpc: false, want_ws: true },
        T {
            name: "ws enabled through API",
            cfg: cfg("", ""),
            f: Some(Box::new(|_n, api| {
                block(api.start_ws(Some("127.0.0.1".into()), Some(0), None, None)).unwrap();
            })),
            want_reachable: true,
            want_handlers: false,
            want_rpc: false,
            want_ws: true,
        },
        T {
            name: "ws stopped through API",
            cfg: cfg("", "127.0.0.1"),
            f: Some(Box::new(|_n, api| {
                block(api.stop_ws()).unwrap();
            })),
            want_reachable: false,
            want_handlers: false,
            want_rpc: false,
            want_ws: false,
        },
        T {
            name: "ws stopped twice",
            cfg: cfg("", "127.0.0.1"),
            f: Some(Box::new(|_n, api| {
                block(api.stop_ws()).unwrap();
                block(api.stop_ws()).unwrap();
            })),
            want_reachable: false,
            want_handlers: false,
            want_rpc: false,
            want_ws: false,
        },
        T {
            name: "ws enabled after RPC",
            cfg: cfg("127.0.0.1", ""),
            f: Some(Box::new(|n, api| {
                let wsport = n.http.port() as isize;
                block(api.start_ws(Some("127.0.0.1".into()), Some(wsport), None, None)).unwrap();
            })),
            want_reachable: true,
            want_handlers: true,
            want_rpc: true,
            want_ws: true,
        },
        T {
            name: "ws enabled after RPC then stopped",
            cfg: cfg("127.0.0.1", ""),
            f: Some(Box::new(|n, api| {
                let wsport = n.http.port() as isize;
                block(api.start_ws(Some("127.0.0.1".into()), Some(wsport), None, None)).unwrap();
                block(api.stop_ws()).unwrap();
            })),
            want_reachable: true,
            want_handlers: true,
            want_rpc: true,
            want_ws: false,
        },
        T {
            name: "rpc stopped with ws enabled",
            cfg: cfg("", ""),
            f: Some(Box::new(|n, api| {
                block(api.start_http(Some("127.0.0.1".into()), Some(0), None, None, None)).unwrap();
                let wsport = n.http.port() as isize;
                block(api.start_ws(Some("127.0.0.1".into()), Some(wsport), None, None)).unwrap();
                block(api.stop_http()).unwrap();
            })),
            want_reachable: false,
            want_handlers: false,
            want_rpc: false,
            want_ws: false,
        },
        T {
            name: "rpc enabled after ws",
            cfg: cfg("", ""),
            f: Some(Box::new(|n, api| {
                block(api.start_ws(Some("127.0.0.1".into()), Some(0), None, None)).unwrap();
                let wsport = n.http.port() as isize;
                block(api.start_http(Some("127.0.0.1".into()), Some(wsport), None, None, None)).unwrap();
            })),
            want_reachable: true,
            want_handlers: true,
            want_rpc: true,
            want_ws: true,
        },
    ];
    let _ = sp;
    for mut t in tests {
        // Apply some sane defaults.
        t.cfg.p2p.no_discovery = true;
        let stack = Node::new(&t.cfg).expect("can't create node");
        // Register the test handler.
        stack.register_handler("test", "/test", Arc::new(|_req| Box::pin(async { http::Response::new(bytes_of("OK")) })));
        stack.start().expect("can't start node");
        // Run the API call hook.
        if let Some(f) = &t.f {
            f(&stack, &PrivateAdminApi::new(&stack));
        }
        // Check if the HTTP endpoints are available.
        let base_url = stack.http_endpoint();
        let reachable = block(check_reachable(&base_url));
        let handlers = block(check_body_ok(&format!("{}/test", base_url)));
        let rpc = block(check_rpc(&base_url));
        let ws = block(check_rpc(&base_url.replacen("http://", "ws://", 1)));
        assert_eq!(reachable, t.want_reachable, "{}: HTTP server reachable", t.name);
        assert_eq!(handlers, t.want_handlers, "{}: RegisterHandler handlers available", t.name);
        assert_eq!(rpc, t.want_rpc, "{}: HTTP RPC available", t.name);
        assert_eq!(ws, t.want_ws, "{}: WS RPC available", t.name);
        stack.close().unwrap();
    }
}

// ---- node_example_test.go ----

/// Go `ExampleLifecycle`: a Lifecycle registered on a node is started and stopped with it.
#[test]
fn example_lifecycle() {
    struct SampleLifecycle(Arc<AtomicBool>, Arc<Mutex<Vec<&'static str>>>);
    impl Lifecycle for SampleLifecycle {
        fn start(&self) -> Result<(), Error> {
            self.1.lock().unwrap().push("Service starting...");
            self.0.store(true, Ordering::SeqCst);
            Ok(())
        }
        fn stop(&self) -> Result<(), Error> {
            self.1.lock().unwrap().push("Service stopping...");
            Ok(())
        }
        fn as_any(self: Arc<Self>) -> Arc<dyn std::any::Any + Send + Sync> {
            self
        }
    }
    let node = Node::new(&Config::default()).expect("Failed to create network node");
    let (flag, log) = (Arc::new(AtomicBool::new(false)), Arc::new(Mutex::new(vec![])));
    node.register_lifecycle(Arc::new(SampleLifecycle(flag.clone(), log.clone())));
    node.start().expect("Failed to start the protocol stack");
    node.close().expect("Failed to stop the protocol stack");
    assert_eq!(*log.lock().unwrap(), vec!["Service starting...", "Service stopping..."]);
    assert!(flag.load(Ordering::SeqCst));
    let _ = default_ipc_endpoint("geth");
}

/// KNOWN-ISSUES #2: static-nodes.json entries named by DNS keep their hostname through node
/// config parsing and are not dropped when the name cannot be resolved at start-up.
#[test]
fn static_nodes_keep_dns_names() {
    let dir = TempDir::new("static-dns-");
    let geth_dir = dir.0.join("geth");
    std::fs::create_dir_all(&geth_dir).unwrap();
    let pk = "c2b5eb3f5dde05f815b63777809ee3e7e0cbb20035a6b00ce327191e6eaa8f26a8d461c9112b7ab94698e7361fa19fd647e603e73239002946d76085b6f928d6";
    let url = format!("enode://{pk}@validator-0.invalid.svc.cluster.local:30303?discport=0");
    std::fs::write(geth_dir.join("static-nodes.json"), serde_json::to_string(&vec![url.clone()]).unwrap()).unwrap();
    let mut c = Config::default();
    c.name = "geth".into();
    c.data_dir = dir.path();
    let got = c.static_nodes();
    assert_eq!(got.len(), 1, "unresolvable DNS static peer must not be dropped");
    assert_eq!(got[0].host(), "validator-0.invalid.svc.cluster.local");
    assert_eq!(got[0].tcp(), 30303);
}
