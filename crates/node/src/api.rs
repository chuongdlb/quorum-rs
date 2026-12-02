//! Port of `node/api.go` (the `admin` and `web3` namespaces) and the `debug` namespace of
//! `internal/debug/api.go` as far as it is meaningful outside the Go runtime.

use crate::errors::Error as NodeError;
use crate::node::Node;
use quorum_common::Bytes;
use quorum_p2p::enode::{valid_schemes, Node as EnodeNode};
use quorum_p2p::server::{NodeInfo, NodeInfoPorts};
use quorum_rpc::stack::{HttpConfig, WsConfig};
use quorum_rpc::{Api, CallContext, Error, Service};
use serde::Serialize;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Weak};

fn stopped() -> Error {
    Error::Other(NodeError::NodeStopped.to_string())
}

fn up(w: &Weak<Node>) -> Result<Arc<Node>, Error> {
    w.upgrade().ok_or_else(stopped)
}

/// Go `QuorumNodeInfo`: an extended nodeInfo to include plugin details for the current node.
#[derive(Serialize)]
pub struct QuorumNodeInfo {
    #[serde(flatten)]
    pub node_info: NodeInfo,
    pub plugins: serde_json::Value,
}

fn parse_enode(url: &str) -> Result<EnodeNode, Error> {
    EnodeNode::parse(valid_schemes(), url).map_err(|e| Error::Other(format!("invalid enode: {}", e)))
}

/// Go `strings.Split(s, ",")` with `strings.TrimSpace` on every element.
fn split_trim(s: &str) -> Vec<String> {
    s.split(',').map(|x| x.trim().to_string()).collect()
}

/// Go `privateAdminAPI`: the administrative API methods exposed only over a secure RPC channel.
#[derive(Clone)]
pub struct PrivateAdminApi {
    node: Weak<Node>,
}

impl PrivateAdminApi {
    pub fn new(node: &Arc<Node>) -> PrivateAdminApi {
        PrivateAdminApi { node: Arc::downgrade(node) }
    }

    fn server(&self) -> Result<Arc<quorum_p2p::server::Server>, Error> {
        Ok(up(&self.node)?.server())
    }

    /// Go `AddPeer`: requests connecting to a remote node, and also maintaining the new
    /// connection at all times, even reconnecting if it is lost.
    pub async fn add_peer(&self, url: &str) -> Result<bool, Error> {
        let server = self.server()?;
        let node = parse_enode(url)?;
        server.add_peer(node).await;
        Ok(true)
    }

    /// Go `RemovePeer`: disconnects from a remote node if the connection exists.
    pub async fn remove_peer(&self, url: &str) -> Result<bool, Error> {
        let server = self.server()?;
        let node = parse_enode(url)?;
        server.remove_peer(&node).await;
        Ok(true)
    }

    /// Go `AddTrustedPeer`: allows a remote node to always connect, even if slots are full.
    pub fn add_trusted_peer(&self, url: &str) -> Result<bool, Error> {
        let server = self.server()?;
        let node = parse_enode(url)?;
        server.add_trusted_peer(node);
        Ok(true)
    }

    /// Go `RemoveTrustedPeer`: removes a remote node from the trusted peer set, but it does
    /// not disconnect it automatically.
    pub fn remove_trusted_peer(&self, url: &str) -> Result<bool, Error> {
        let server = self.server()?;
        let node = parse_enode(url)?;
        server.remove_trusted_peer(node);
        Ok(true)
    }

    /// Go `PeerEvents`: creates an RPC subscription which receives peer events from the
    /// node's p2p server.
    pub async fn peer_events(&self, ctx: &CallContext) -> Result<quorum_rpc::Subscription, Error> {
        let server = self.server()?;
        let notifier = ctx.notifier().ok_or(Error::NotificationsUnsupported)?;
        let rpc_sub = notifier.create_subscription().await;
        let id = rpc_sub.id.clone();
        let sub_state = rpc_sub.clone();
        let mut events = server.subscribe_events();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    ev = events.recv() => match ev {
                        Some(ev) => { let _ = notifier.notify(&id, &ev).await; }
                        None => return,
                    },
                    _ = sub_state.err() => return,
                    _ = notifier.closed() => return,
                }
            }
        });
        Ok(rpc_sub)
    }

    /// Go `StartHTTP`: starts the HTTP RPC API server.
    pub async fn start_http(&self, host: Option<String>, port: Option<isize>, cors: Option<String>, apis: Option<String>, vhosts: Option<String>) -> Result<bool, Error> {
        let node = up(&self.node)?;
        let (host, port, config, tls, auth, rpc_apis, http) = {
            // Hold the node lock like Go does.
            let guard = node.lock.lock().unwrap();
            let cfg = &node.config;
            // Determine host and port.
            let host = host.unwrap_or_else(|| if cfg.http_host.is_empty() { crate::defaults::DEFAULT_HTTP_HOST.to_string() } else { cfg.http_host.clone() });
            let port = port.map(|p| p as i64).unwrap_or(cfg.http_port);
            // Determine config.
            let mut config = HttpConfig {
                cors_allowed_origins: cfg.http_cors.clone(),
                vhosts: cfg.http_virtual_hosts.clone(),
                modules: cfg.http_modules.clone(),
                prefix: String::new(),
            };
            if let Some(c) = cors {
                config.cors_allowed_origins = split_trim(&c);
            }
            if vhosts.is_some() {
                // Go quirk: the vhosts are derived from *host, not *vhosts.
                config.vhosts = split_trim(&host);
            }
            if let Some(a) = apis {
                config.modules = split_trim(&a);
            }
            let (tls, auth) = node.get_security_supports().map_err(|e| Error::Other(e.to_string()))?;
            (host, port, config, tls, auth, guard.rpc_apis.clone(), node.http.clone())
        };
        let port = u16::try_from(port).map_err(|_| Error::Other(format!("invalid port {}", port)))?;
        http.set_listen_addr(&host, port)?;
        http.enable_rpc(&rpc_apis, config, auth)?;
        http.start(tls.as_deref()).await?;
        Ok(true)
    }

    /// Go `StartRPC`: deprecated, use `start_http`.
    pub async fn start_rpc(&self, host: Option<String>, port: Option<isize>, cors: Option<String>, apis: Option<String>, vhosts: Option<String>) -> Result<bool, Error> {
        log::warn!("Deprecation warning method=admin.StartRPC use-instead=admin.StartHTTP");
        self.start_http(host, port, cors, apis, vhosts).await
    }

    /// Go `StopHTTP`: shuts down the HTTP server.
    pub async fn stop_http(&self) -> Result<bool, Error> {
        up(&self.node)?.http.stop().await;
        Ok(true)
    }

    /// Go `StopRPC`: deprecated, use `stop_http`.
    pub async fn stop_rpc(&self) -> Result<bool, Error> {
        log::warn!("Deprecation warning method=admin.StopRPC use-instead=admin.StopHTTP");
        self.stop_http().await
    }

    /// Go `StartWS`: starts the websocket RPC API server.
    pub async fn start_ws(&self, host: Option<String>, port: Option<isize>, allowed_origins: Option<String>, apis: Option<String>) -> Result<bool, Error> {
        let node = up(&self.node)?;
        let (host, port, config, tls, auth, rpc_apis) = {
            let guard = node.lock.lock().unwrap();
            let cfg = &node.config;
            let host = host.unwrap_or_else(|| if cfg.ws_host.is_empty() { crate::defaults::DEFAULT_WS_HOST.to_string() } else { cfg.ws_host.clone() });
            let port = port.map(|p| p as i64).unwrap_or(cfg.ws_port);
            let mut config = WsConfig { modules: cfg.ws_modules.clone(), origins: cfg.ws_origins.clone(), prefix: String::new() };
            if let Some(a) = apis {
                config.modules = split_trim(&a);
            }
            if let Some(o) = allowed_origins {
                config.origins = split_trim(&o);
            }
            let (tls, auth) = node.get_security_supports().map_err(|e| Error::Other(e.to_string()))?;
            (host, port, config, tls, auth, guard.rpc_apis.clone())
        };
        // Enable WebSocket on the server.
        let server = node.ws_server_for_port(port);
        let p = u16::try_from(port).map_err(|_| Error::Other(format!("invalid port {}", port)))?;
        server.set_listen_addr(&host, p)?;
        server.enable_ws(&rpc_apis, config, auth)?;
        server.start(tls.as_deref()).await?;
        log::info!("WebSocket endpoint opened url={}", node.ws_endpoint());
        Ok(true)
    }

    /// Go `StopWS`: terminates all WebSocket servers.
    pub async fn stop_ws(&self) -> Result<bool, Error> {
        let node = up(&self.node)?;
        node.http.stop_ws().await;
        node.ws.stop().await;
        Ok(true)
    }

    fn service(self) -> Service {
        let mut s = Service::named("*node.privateAdminAPI");
        let a = self.clone();
        s = s.async_method("addPeer", move |_c: CallContext, url: String| {
            let a = a.clone();
            async move { a.add_peer(&url).await }
        });
        let a = self.clone();
        s = s.async_method("removePeer", move |_c: CallContext, url: String| {
            let a = a.clone();
            async move { a.remove_peer(&url).await }
        });
        let a = self.clone();
        s = s.method("addTrustedPeer", move |url: String| a.add_trusted_peer(&url));
        let a = self.clone();
        s = s.method("removeTrustedPeer", move |url: String| a.remove_trusted_peer(&url));
        let a = self.clone();
        s = s.subscription("peerEvents", move |ctx: CallContext| {
            let a = a.clone();
            async move { a.peer_events(&ctx).await }
        });
        for name in ["startHTTP", "startRPC"] {
            let a = self.clone();
            let deprecated = name == "startRPC";
            s = s.async_method(name, move |_c: CallContext, host: Option<String>, port: Option<isize>, cors: Option<String>, apis: Option<String>, vhosts: Option<String>| {
                let a = a.clone();
                async move {
                    if deprecated {
                        a.start_rpc(host, port, cors, apis, vhosts).await
                    } else {
                        a.start_http(host, port, cors, apis, vhosts).await
                    }
                }
            });
        }
        for name in ["stopHTTP", "stopRPC"] {
            let a = self.clone();
            let deprecated = name == "stopRPC";
            s = s.async_method(name, move |_c: CallContext| {
                let a = a.clone();
                async move {
                    if deprecated {
                        a.stop_rpc().await
                    } else {
                        a.stop_http().await
                    }
                }
            });
        }
        let a = self.clone();
        s = s.async_method("startWS", move |_c: CallContext, host: Option<String>, port: Option<isize>, origins: Option<String>, apis: Option<String>| {
            let a = a.clone();
            async move { a.start_ws(host, port, origins, apis).await }
        });
        let a = self;
        s = s.async_method("stopWS", move |_c: CallContext| {
            let a = a.clone();
            async move { a.stop_ws().await }
        });
        s
    }
}

/// Go `publicAdminAPI`: administrative API methods exposed over both secure and unsecure RPC
/// channels.
#[derive(Clone)]
pub struct PublicAdminApi {
    node: Weak<Node>,
}

impl PublicAdminApi {
    pub fn new(node: &Arc<Node>) -> PublicAdminApi {
        PublicAdminApi { node: Arc::downgrade(node) }
    }

    /// Go `Peers`: all the information we know about each individual peer at the protocol
    /// granularity.
    pub async fn peers(&self) -> Result<Vec<quorum_p2p::peer::PeerInfo>, Error> {
        Ok(up(&self.node)?.server().peers_info().await)
    }

    /// Go `Qpeers`.
    pub async fn qpeers(&self) -> Result<Option<Vec<quorum_p2p::peer::PeerInfo>>, Error> {
        match up(&self.node)?.qserver() {
            Some(q) => Ok(Some(q.peers_info().await)),
            None => Ok(None),
        }
    }

    /// Go `NodeInfo`: all the information we know about the host node at the protocol
    /// granularity.
    pub fn node_info(&self) -> Result<QuorumNodeInfo, Error> {
        let node = up(&self.node)?;
        Ok(QuorumNodeInfo { node_info: node.server().node_info(), plugins: node.plugin_manager().plugins_info() })
    }

    /// Go `QnodeInfo`.
    pub fn qnode_info(&self) -> Result<Option<QuorumNodeInfo>, Error> {
        let node = up(&self.node)?;
        // Go leaves `Plugins` nil, which marshals as `null`.
        Ok(node.qserver().map(|q| QuorumNodeInfo { node_info: q.node_info(), plugins: serde_json::Value::Null }))
    }

    /// Go `Datadir`: the current data directory the node is using.
    pub fn datadir(&self) -> Result<String, Error> {
        Ok(up(&self.node)?.data_dir())
    }

    fn service(self) -> Service {
        let mut s = Service::named("*node.publicAdminAPI");
        let a = self.clone();
        s = s.async_method("peers", move |_c: CallContext| {
            let a = a.clone();
            async move { a.peers().await }
        });
        let a = self.clone();
        s = s.async_method("qpeers", move |_c: CallContext| {
            let a = a.clone();
            async move { a.qpeers().await }
        });
        let a = self.clone();
        s = s.method("nodeInfo", move || a.node_info());
        let a = self.clone();
        s = s.method("qnodeInfo", move || a.qnode_info());
        let a = self;
        s = s.method("datadir", move || a.datadir());
        s
    }
}

/// Go `publicWeb3API`: helper utils.
#[derive(Clone)]
pub struct PublicWeb3Api {
    node: Weak<Node>,
}

impl PublicWeb3Api {
    pub fn new(node: &Arc<Node>) -> PublicWeb3Api {
        PublicWeb3Api { node: Arc::downgrade(node) }
    }

    /// Go `ClientVersion`: the node name.
    pub fn client_version(&self) -> Result<String, Error> {
        Ok(up(&self.node)?.server().config().name.clone())
    }

    /// Go `Sha3`: applies the ethereum sha3 implementation on the input.
    pub fn sha3(&self, input: &[u8]) -> Bytes {
        Bytes::from(quorum_common::keccak256(input).as_ref().to_vec())
    }

    fn service(self) -> Service {
        let a = self.clone();
        Service::named("*node.publicWeb3API").method("clientVersion", move || a.client_version()).method("sha3", move |input: Bytes| Ok::<_, Error>(self.sha3(input.as_ref())))
    }
}

/// Go `Node.apis`: the collection of built-in RPC APIs.
pub fn apis(node: &Arc<Node>) -> Vec<Api> {
    vec![
        Api { namespace: "admin".into(), version: "1.0".into(), service: PrivateAdminApi::new(node).service(), public: false },
        Api { namespace: "admin".into(), version: "1.0".into(), service: PublicAdminApi::new(node).service(), public: true },
        Api { namespace: "debug".into(), version: "1.0".into(), service: debug_handler(), public: false },
        Api { namespace: "web3".into(), version: "1.0".into(), service: PublicWeb3Api::new(node).service(), public: true },
    ]
}

static GC_PERCENT: AtomicI64 = AtomicI64::new(100);

/// Go `debug.Handler` (`internal/debug`): the methods that do not depend on the Go runtime
/// profiler/GC. The profiling methods are registered and answer with an error naming the
/// missing feature (listed as a gap).
fn debug_handler() -> Service {
    let mut s = Service::named("*debug.HandlerT");
    s = s.method("verbosity", |level: isize| {
        set_verbosity(level as i64);
        Ok::<_, Error>(())
    });
    s = s.method("vmodule", |pattern: String| validate_vmodule(&pattern));
    s = s.method("backtraceAt", |location: String| validate_backtrace_at(&location));
    s = s.method("stacks", || Ok::<_, Error>(std::backtrace::Backtrace::force_capture().to_string()));
    s = s.method("freeOSMemory", || Ok::<_, Error>(()));
    s = s.method("setGCPercent", |v: isize| Ok::<_, Error>(GC_PERCENT.swap(v as i64, Ordering::SeqCst) as isize));
    s = s.method("memStats", || Err::<(), _>(unsupported("memStats")));
    s = s.method("gcStats", || Err::<(), _>(unsupported("gcStats")));
    s = s.method("cpuProfile", |_f: String, _n: usize| Err::<(), _>(unsupported("cpuProfile")));
    s = s.method("startCPUProfile", |_f: String| Err::<(), _>(unsupported("startCPUProfile")));
    s = s.method("stopCPUProfile", || Err::<(), _>(unsupported("stopCPUProfile")));
    s = s.method("goTrace", |_f: String, _n: usize| Err::<(), _>(unsupported("goTrace")));
    s = s.method("startGoTrace", |_f: String| Err::<(), _>(unsupported("startGoTrace")));
    s = s.method("stopGoTrace", || Err::<(), _>(unsupported("stopGoTrace")));
    s = s.method("blockProfile", |_f: String, _n: usize| Err::<(), _>(unsupported("blockProfile")));
    s = s.method("setBlockProfileRate", |_r: isize| Err::<(), _>(unsupported("setBlockProfileRate")));
    s = s.method("writeBlockProfile", |_f: String| Err::<(), _>(unsupported("writeBlockProfile")));
    s = s.method("mutexProfile", |_f: String, _n: usize| Err::<(), _>(unsupported("mutexProfile")));
    s = s.method("setMutexProfileFraction", |_r: isize| Err::<(), _>(unsupported("setMutexProfileFraction")));
    s = s.method("writeMutexProfile", |_f: String| Err::<(), _>(unsupported("writeMutexProfile")));
    s = s.method("writeMemProfile", |_f: String| Err::<(), _>(unsupported("writeMemProfile")));
    s
}

fn unsupported(m: &str) -> Error {
    Error::Other(format!("debug_{} is not supported: it exposes Go runtime internals", m))
}

static VERBOSITY: AtomicI64 = AtomicI64::new(3);

/// Go `Handler.Verbosity`: sets the log verbosity ceiling (until `quorum-log` lands this maps
/// onto the `log` facade's max level).
pub fn set_verbosity(level: i64) {
    VERBOSITY.store(level, Ordering::SeqCst);
    let f = match level {
        i64::MIN..=0 => log::LevelFilter::Off,
        1 => log::LevelFilter::Error,
        2 => log::LevelFilter::Warn,
        3 => log::LevelFilter::Info,
        4 => log::LevelFilter::Debug,
        _ => log::LevelFilter::Trace,
    };
    log::set_max_level(f);
}

/// The current verbosity set through [`set_verbosity`].
pub fn verbosity() -> i64 {
    VERBOSITY.load(Ordering::SeqCst)
}

/// Go `GlogHandler.Vmodule` rule validation (the filter itself is not applied until
/// `quorum-log` lands; the accepted syntax and the error text are Go's).
fn validate_vmodule(ruleset: &str) -> Result<(), Error> {
    let err = || Error::Other("expect comma-separated list of filename=N".into());
    for rule in ruleset.split(',') {
        // Empty strings such as from a trailing comma can be ignored
        if rule.is_empty() {
            continue;
        }
        // Ensure we have a pattern = level filter rule
        let parts: Vec<&str> = rule.split('=').collect();
        if parts.len() != 2 {
            return Err(err());
        }
        let (pattern, level) = (parts[0].trim(), parts[1].trim());
        if pattern.is_empty() || level.is_empty() {
            return Err(err());
        }
        // Parse the level (Go strconv.Atoi)
        if level.parse::<i64>().is_err() {
            return Err(err());
        }
    }
    Ok(())
}

/// Go `GlogHandler.BacktraceAt`: `file.go:234`.
fn validate_backtrace_at(location: &str) -> Result<(), Error> {
    let err = || Error::Other("expect file.go:234".into());
    // Ensure the backtrace location contains two non-empty elements
    let parts: Vec<&str> = location.split(':').collect();
    if parts.len() != 2 {
        return Err(err());
    }
    let (file, line) = (parts[0].trim(), parts[1].trim());
    if file.is_empty() || line.is_empty() {
        return Err(err());
    }
    // Ensure the .go prefix is present and the line is valid
    if !file.ends_with(".go") || line.parse::<i64>().is_err() {
        return Err(err());
    }
    Ok(())
}

#[allow(dead_code)]
fn _info_types(_: NodeInfoPorts) {}
