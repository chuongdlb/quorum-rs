//! Port of `node/node.go`: the container on which services are registered.

use crate::api;
use crate::config::{abs, create_dir_all_mode, make_account_manager, Config};
use crate::errors::{convert_file_lock_error, Error, StopError};
use crate::event::{InProcServerReadyEvent, TypeMux};
use crate::flock;
use crate::plugin::{EmptyPluginManager, PluginManager};
use quorum_accounts::manager::Manager;
use quorum_ethdb::rawdb;
use quorum_p2p::protocol::Protocol;
use quorum_p2p::server::Server as P2pServer;
use quorum_rpc::stack::{HttpConfig, HttpServer, IpcServer, TlsConfigurationSource, WsConfig};
use quorum_rpc::{Api, Client, Server as RpcServer};
use quorum_types::PrivateStateIdentifier;
use std::any::Any;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, Weak};

/// Go `node.Lifecycle`: encompasses the behavior of services that are started and stopped
/// with the node. Lifecycle objects can be registered in a node.
pub trait Lifecycle: Send + Sync + 'static {
    /// Called after all services have been constructed and the networking layer was also
    /// initialized to spawn any threads required by the service.
    fn start(&self) -> Result<(), Error>;
    /// Terminates all threads belonging to the service, blocking until they are all terminated.
    fn stop(&self) -> Result<(), Error>;
    /// The Go type name (`%T`) used to key stop errors.
    fn type_name(&self) -> String {
        "lifecycle".to_string()
    }
    /// For [`Node::lifecycle`] lookups by concrete type.
    fn as_any(self: Arc<Self>) -> Arc<dyn Any + Send + Sync>;
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Initializing,
    Running,
    Closed,
}

pub(crate) struct Inner {
    state: State,
    lifecycles: Vec<Arc<dyn Lifecycle>>,
    pub(crate) rpc_apis: Vec<Api>,
    databases: Vec<Arc<dyn quorum_ethdb::Database>>,
    p2p_config: quorum_p2p::server::Config,
    qp2p_config: Option<quorum_p2p::server::Config>,
    server: Arc<P2pServer>,
    qserver: Option<Arc<P2pServer>>,
}

/// Go `node.Node`: a container on which services can be registered.
pub struct Node {
    pub(crate) config: Config,
    rt: Mutex<Option<tokio::runtime::Runtime>>,
    handle: tokio::runtime::Handle,
    accman: Arc<Manager>,
    ephem_keystore: String,
    dir_lock: Mutex<Option<std::fs::File>>,
    stop: (Mutex<bool>, Condvar),
    start_stop_lock: Mutex<()>,
    pub(crate) lock: Mutex<Inner>,
    pub http: Arc<HttpServer>,
    pub ws: Arc<HttpServer>,
    ipc: IpcServer,
    inproc_handler: Arc<RpcServer>,
    eventmux: Arc<TypeMux>,
    plugin_manager: Mutex<Arc<dyn PluginManager>>,
    me: Weak<Node>,
}

/// Go `validatePrefix`.
fn validate_prefix(what: &str, path: &str) -> Result<(), Error> {
    quorum_rpc::stack::validate_prefix(what, path).map_err(Error::from)
}

impl Node {
    /// Go `New`: creates a new P2P node, ready for protocol registration.
    pub fn new(conf: &Config) -> Result<Arc<Node>, Error> {
        // Copy config and resolve the datadir so future changes to the current working
        // directory don't affect the node.
        let mut conf = conf.clone();
        if !conf.data_dir.is_empty() {
            conf.data_dir = abs(&conf.data_dir)?;
        }
        // Ensure that the instance name doesn't cause weird conflicts with other files in the
        // data directory.
        if conf.name.contains('/') || conf.name.contains('\\') {
            return Err(Error::Other("Config.Name must not contain '/' or '\\'".into()));
        }
        if conf.name == quorum_p2p::datadir::DATADIR_DEFAULT_KEY_STORE {
            return Err(Error::Other(format!("Config.Name cannot be \"{}\"", quorum_p2p::datadir::DATADIR_DEFAULT_KEY_STORE)));
        }
        if conf.name.ends_with(".ipc") {
            return Err(Error::Other("Config.Name cannot end in \".ipc\"".into()));
        }

        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().thread_name("node-rt").build().map_err(|e| Error::Other(e.to_string()))?;
        let handle = rt.handle().clone();

        // Register built-in APIs and open the instance directory lock before anything else
        // observable happens (Go order: APIs, lock, account manager, p2p config).
        let p2p_config = conf.p2p.clone();
        let mut dir_lock = None;
        if !conf.data_dir.is_empty() {
            let instdir = Path::new(&conf.data_dir).join(conf.name_());
            create_dir_all_mode(&instdir, 0o700)?;
            // Lock the instance directory to prevent concurrent use by another instance as
            // well as accidental use of the instance directory as a database.
            dir_lock = Some(flock::flock(&instdir.join("LOCK")).map_err(convert_file_lock_error)?);
        }
        // Ensure that the AccountManager method works before the node has started. We rely
        // on this in cmd/geth.
        let (accman, ephem) = match make_account_manager(&conf) {
            Ok(v) => v,
            Err(e) => {
                if let Some(f) = dir_lock.take() {
                    let _ = flock::release(f);
                }
                return Err(e);
            }
        };

        // Initialize the p2p server. This creates the node key and discovery databases.
        let mut p2p_config = p2p_config;
        p2p_config.private_key = Some(conf.node_key());
        p2p_config.name = conf.node_name();
        if p2p_config.static_nodes.is_empty() {
            p2p_config.static_nodes = conf.static_nodes();
        }
        if p2p_config.trusted_nodes.is_empty() {
            p2p_config.trusted_nodes = conf.trusted_nodes();
        }
        if p2p_config.node_database.is_empty() {
            p2p_config.node_database = conf.node_db();
        }
        let qp2p_config = conf.qp2p.clone().map(|mut q| {
            q.private_key = Some(conf.node_key());
            q.name = "qgeth".to_string();
            q.node_database = conf.qnode_db();
            q.data_dir = conf.data_dir.clone();
            q
        });

        // Check HTTP/WS prefixes are valid.
        let check = validate_prefix("HTTP", &conf.http_path_prefix).and_then(|_| validate_prefix("WebSocket", &conf.ws_path_prefix));
        if let Err(e) = check {
            let _ = accman.close();
            if !ephem.is_empty() {
                let _ = std::fs::remove_dir_all(&ephem);
            }
            if let Some(f) = dir_lock.take() {
                let _ = flock::release(f);
            }
            return Err(e);
        }

        // Quorum
        p2p_config.enable_node_permission = conf.enable_node_permission;
        p2p_config.data_dir = conf.data_dir.clone();

        // Configure RPC servers.
        let http = HttpServer::with_multitenancy(Some(conf.http_timeouts), conf.enable_multitenancy);
        let ws = HttpServer::with_multitenancy(Some(quorum_rpc::http::DEFAULT_HTTP_TIMEOUTS), conf.enable_multitenancy);
        let ipc = IpcServer::new(&conf.ipc_endpoint()).with_multitenancy(conf.enable_multitenancy);

        let server = P2pServer::new(p2p_config.clone());
        let qserver = qp2p_config.clone().map(P2pServer::new);
        let inproc = Arc::new(RpcServer::new_protected(None, conf.enable_multitenancy));

        let node = Arc::new_cyclic(|me| Node {
            config: conf,
            rt: Mutex::new(Some(rt)),
            handle,
            accman: Arc::new(accman),
            ephem_keystore: ephem,
            dir_lock: Mutex::new(dir_lock),
            stop: (Mutex::new(false), Condvar::new()),
            start_stop_lock: Mutex::new(()),
            lock: Mutex::new(Inner {
                state: State::Initializing,
                lifecycles: vec![],
                rpc_apis: vec![],
                databases: vec![],
                p2p_config,
                qp2p_config,
                server,
                qserver,
            }),
            http,
            ws,
            ipc,
            inproc_handler: inproc,
            eventmux: Arc::new(TypeMux::new()),
            plugin_manager: Mutex::new(Arc::new(EmptyPluginManager)),
            me: me.clone(),
        });
        let apis = api::apis(&node);
        node.lock.lock().unwrap().rpc_apis.extend(apis);
        Ok(node)
    }

    fn block_on<F: std::future::Future>(&self, f: F) -> F::Output {
        self.handle.block_on(f)
    }

    /// Go `Start`: starts all registered lifecycles, RPC services and p2p networking. A node
    /// can only be started once.
    pub fn start(&self) -> Result<(), Error> {
        let _ss = self.start_stop_lock.lock().unwrap();
        let mut inner = self.lock.lock().unwrap();
        match inner.state {
            State::Running => return Err(Error::NodeRunning),
            State::Closed => return Err(Error::NodeStopped),
            State::Initializing => {}
        }
        inner.state = State::Running;

        // Quorum: start the plugin manager before as might be needed for TLS and Auth
        // manager for networking/rpc.
        if let Err(e) = self.plugin_manager().start() {
            drop(inner);
            let _ = self.do_close(vec![]);
            return Err(e);
        }

        // open networking and RPC endpoints
        let err = self.open_endpoints(&inner);
        let lifecycles = inner.lifecycles.clone();
        drop(inner);

        // Check if endpoint startup failed.
        if let Err(e) = err {
            let _ = self.do_close(vec![]);
            return Err(e);
        }
        // Start all registered lifecycles.
        let mut started: Vec<Arc<dyn Lifecycle>> = vec![];
        let mut err = None;
        for l in lifecycles {
            if let Err(e) = l.start() {
                err = Some(e);
                break;
            }
            started.push(l);
        }
        // Check if any lifecycle failed to start.
        if let Some(e) = err {
            let _ = self.stop_services(&started);
            let _ = self.do_close(vec![]);
            return Err(e);
        }
        Ok(())
    }

    /// Go `Close`: stops the Node and releases resources acquired in the constructor.
    pub fn close(&self) -> Result<(), Error> {
        let _ss = self.start_stop_lock.lock().unwrap();
        let state = self.lock.lock().unwrap().state;
        match state {
            // The node was never started.
            State::Initializing => self.do_close(vec![]),
            // The node was started, release resources acquired by Start().
            State::Running => {
                let lifecycles = self.lock.lock().unwrap().lifecycles.clone();
                let mut errs = vec![];
                if let Err(e) = self.stop_services(&lifecycles) {
                    errs.push(e);
                }
                self.do_close(errs)
            }
            State::Closed => Err(Error::NodeStopped),
        }
    }

    /// Go `doClose`: releases resources acquired by New(), collecting errors.
    fn do_close(&self, mut errs: Vec<Error>) -> Result<(), Error> {
        // Close databases. This needs the lock because it needs to synchronize with OpenDatabase*.
        {
            let mut inner = self.lock.lock().unwrap();
            inner.state = State::Closed;
            for db in inner.databases.drain(..) {
                if let Err(e) = db.close() {
                    errs.push(Error::Other(e.to_string()));
                }
            }
        }
        if let Err(e) = self.accman.close() {
            errs.push(Error::Other(e.to_string()));
        }
        if !self.ephem_keystore.is_empty() {
            if let Err(e) = std::fs::remove_dir_all(&self.ephem_keystore) {
                errs.push(e.into());
            }
        }
        // Release instance directory lock.
        self.close_data_dir();
        // Unblock Wait.
        *self.stop.0.lock().unwrap() = true;
        self.stop.1.notify_all();
        // Report any errors that might have occurred.
        match errs.len() {
            0 => Ok(()),
            1 => Err(errs.remove(0)),
            _ => Err(Error::Other(format!("[{}]", errs.iter().map(|e| e.to_string()).collect::<Vec<_>>().join(" ")))),
        }
    }

    /// Go `openEndpoints`: starts all network and RPC endpoints.
    fn open_endpoints(&self, inner: &Inner) -> Result<(), Error> {
        // start networking endpoints
        log::info!("Starting peer-to-peer node instance={}", inner.server.config().name);
        self.block_on(inner.server.start()).map_err(|e| Error::Other(e.to_string()))?;
        // Quorum
        if let Some(q) = &inner.qserver {
            self.block_on(q.start()).map_err(|e| Error::Other(e.to_string()))?;
        }
        // start RPC endpoints
        let err = self.block_on(self.start_rpc(&inner.rpc_apis));
        if err.is_err() {
            self.block_on(self.stop_rpc());
            self.block_on(inner.server.stop());
        }
        err
    }

    /// Go `stopServices`: terminates running services, RPC and p2p networking. It is the
    /// inverse of Start.
    fn stop_services(&self, running: &[Arc<dyn Lifecycle>]) -> Result<(), Error> {
        self.block_on(self.stop_rpc());
        // Stop running lifecycles in reverse order.
        let mut failure = StopError::default();
        // Quorum
        if let Err(e) = self.plugin_manager().stop() {
            failure.services.insert("*plugin.PluginManager".into(), e.to_string());
        }
        for l in running.iter().rev() {
            if let Err(e) = l.stop() {
                failure.services.insert(l.type_name(), e.to_string());
            }
        }
        // Stop p2p networking.
        let (server, qserver) = {
            let inner = self.lock.lock().unwrap();
            (inner.server.clone(), inner.qserver.clone())
        };
        self.block_on(server.stop());
        if let Some(q) = qserver {
            self.block_on(q.stop());
        }
        if !failure.services.is_empty() {
            return Err(Error::Stop(failure));
        }
        Ok(())
    }

    fn close_data_dir(&self) {
        // Release instance directory lock.
        if let Some(f) = self.dir_lock.lock().unwrap().take() {
            if let Err(e) = flock::release(f) {
                log::error!("Can't release datadir lock err={}", e);
            }
        }
    }

    /// Go `startRPC`: configures all the various RPC endpoints during node startup. It's not
    /// meant to be called at any time afterwards as it makes certain assumptions about the
    /// state of the node.
    async fn start_rpc(&self, apis: &[Api]) -> Result<(), Error> {
        self.start_in_proc(apis).await?;

        // Configure IPC.
        if !self.ipc_endpoint().is_empty() {
            self.ipc.start(apis).await?;
        }

        let (tls, auth) = self.get_security_supports()?;

        // Configure HTTP.
        if !self.config.http_host.is_empty() {
            let config = HttpConfig {
                cors_allowed_origins: self.config.http_cors.clone(),
                vhosts: self.config.http_virtual_hosts.clone(),
                modules: self.config.http_modules.clone(),
                prefix: self.config.http_path_prefix.clone(),
            };
            let server = &self.http;
            server.set_listen_addr(&self.config.http_host, port_u16(self.config.http_port)?)?;
            server.enable_rpc(apis, config, auth.clone())?;
        }

        // Configure WebSocket.
        if !self.config.ws_host.is_empty() {
            let server = self.ws_server_for_port(self.config.ws_port);
            let config = WsConfig { modules: self.config.ws_modules.clone(), origins: self.config.ws_origins.clone(), prefix: self.config.ws_path_prefix.clone() };
            server.set_listen_addr(&self.config.ws_host, port_u16(self.config.ws_port)?)?;
            server.enable_ws(apis, config, auth)?;
        }

        self.http.start(tls.as_deref()).await?;
        self.ws.start(tls.as_deref()).await?;
        Ok(())
    }

    /// Go `wsServerForPort`.
    pub(crate) fn ws_server_for_port(&self, port: i64) -> Arc<HttpServer> {
        if self.config.http_host.is_empty() || i64::from(self.http.port()) == port {
            return self.http.clone();
        }
        self.ws.clone()
    }

    async fn stop_rpc(&self) {
        self.http.stop().await;
        self.ws.stop().await;
        let _ = self.ipc.stop();
        self.stop_in_proc();
    }

    /// Go `startInProc`: registers all RPC APIs on the inproc server.
    async fn start_in_proc(&self, apis: &[Api]) -> Result<(), Error> {
        for api in apis {
            self.inproc_handler.register_name(&api.namespace, &api.service)?;
        }
        self.eventmux.post(InProcServerReadyEvent);
        Ok(())
    }

    /// Go `stopInProc`: terminates the in-process RPC endpoint.
    fn stop_in_proc(&self) {
        self.inproc_handler.stop();
    }

    /// Go `Wait`: blocks until the node is closed.
    pub fn wait(&self) {
        let mut g = self.stop.0.lock().unwrap();
        while !*g {
            g = self.stop.1.wait(g).unwrap();
        }
    }

    /// Go `RegisterLifecycle`: registers the given Lifecycle on the node. Panics like Go when
    /// the node is no longer initializing or the lifecycle is registered twice.
    pub fn register_lifecycle(&self, lifecycle: Arc<dyn Lifecycle>) {
        let mut inner = self.lock.lock().unwrap();
        if inner.state != State::Initializing {
            panic!("can't register lifecycle on running/stopped node");
        }
        if inner.lifecycles.iter().any(|l| Arc::ptr_eq(l, &lifecycle)) {
            panic!("attempt to register lifecycle {} more than once", lifecycle.type_name());
        }
        inner.lifecycles.push(lifecycle);
    }

    /// The registered lifecycle set contains `l` (Go tests read `stack.lifecycles`).
    pub fn has_lifecycle(&self, l: &Arc<dyn Lifecycle>) -> bool {
        self.lock.lock().unwrap().lifecycles.iter().any(|x| Arc::ptr_eq(x, l))
    }

    /// The registered RPC APIs (Go tests read `stack.rpcAPIs`).
    pub fn registered_apis(&self) -> Vec<Api> {
        self.lock.lock().unwrap().rpc_apis.clone()
    }

    /// Go `RegisterProtocols`: adds backend's protocols to the node's p2p server. The server
    /// is rebuilt with the extended config (it cannot be started yet).
    pub fn register_protocols(&self, protocols: Vec<Protocol>) {
        let mut inner = self.lock.lock().unwrap();
        if inner.state != State::Initializing {
            panic!("can't register protocols on running/stopped node");
        }
        inner.p2p_config.protocols.extend(protocols);
        inner.server = P2pServer::new(inner.p2p_config.clone());
    }

    /// Go `RegisterQProtocols`.
    pub fn register_q_protocols(&self, protocols: Vec<Protocol>) {
        let mut inner = self.lock.lock().unwrap();
        if inner.state != State::Initializing {
            panic!("can't register protocols on running/stopped node");
        }
        let cfg = inner.qp2p_config.as_mut().expect("nil pointer dereference: qserver");
        cfg.protocols.extend(protocols);
        let c = cfg.clone();
        inner.qserver = Some(P2pServer::new(c));
    }

    /// Go `RegisterAPIs`: registers the APIs a service provides on the node.
    pub fn register_apis(&self, apis: Vec<Api>) {
        let mut inner = self.lock.lock().unwrap();
        if inner.state != State::Initializing {
            panic!("can't register APIs on running/stopped node");
        }
        inner.rpc_apis.extend(apis);
    }

    /// Go `RegisterHandler`: mounts a handler on the given path on the canonical HTTP server.
    ///
    /// The name of the handler is shown in a log message when the HTTP server starts and
    /// should be a descriptive term for the service provided by the handler.
    pub fn register_handler(&self, name: &str, path: &str, handler: quorum_rpc::websocket::HttpHandler) {
        let inner = self.lock.lock().unwrap();
        if inner.state != State::Initializing {
            panic!("can't register HTTP handler on running/stopped node");
        }
        self.http.register_handler(name, path, handler);
    }

    /// Go `Attach`: creates an RPC client attached to an in-process API handler.
    pub async fn attach(&self) -> Result<Client, Error> {
        Ok(self.inproc_handler.dial_inproc().await)
    }

    /// Go `AttachWithPSI`: a PSI-specific RPC client attached to an in-process API handler.
    pub async fn attach_with_psi(&self, psi: PrivateStateIdentifier) -> Result<Client, Error> {
        let client = self.attach().await?;
        Ok(client.with_psi(psi))
    }

    /// Go `RPCHandler`: the in-process RPC request handler.
    pub fn rpc_handler(&self) -> Result<Arc<RpcServer>, Error> {
        let inner = self.lock.lock().unwrap();
        if inner.state == State::Closed {
            return Err(Error::NodeStopped);
        }
        Ok(self.inproc_handler.clone())
    }

    /// Go `Config`.
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Go `Server`: the currently running P2P network layer. Callers should not start or stop it.
    pub fn server(&self) -> Arc<P2pServer> {
        self.lock.lock().unwrap().server.clone()
    }

    /// Go `QServer`.
    pub fn qserver(&self) -> Option<Arc<P2pServer>> {
        self.lock.lock().unwrap().qserver.clone()
    }

    /// Go `DataDir`.
    pub fn data_dir(&self) -> String {
        self.config.data_dir.clone()
    }

    /// Go `InstanceDir`.
    pub fn instance_dir(&self) -> String {
        self.config.instance_dir()
    }

    /// Go `AccountManager`.
    pub fn account_manager(&self) -> &Manager {
        &self.accman
    }

    /// `AccountManager` as a shared handle (the RPC backend keeps one).
    pub fn account_manager_arc(&self) -> Arc<Manager> {
        self.accman.clone()
    }

    /// Go `IPCEndpoint`.
    pub fn ipc_endpoint(&self) -> String {
        self.config.ipc_endpoint()
    }

    /// Go `HTTPEndpoint`: the URL of the HTTP server. Note that this URL does not contain the
    /// JSON-RPC path prefix set by HTTPPathPrefix.
    pub fn http_endpoint(&self) -> String {
        format!("http://{}", self.http.listen_addr())
    }

    /// Go `WSEndpoint`: the current JSON-RPC over WebSocket endpoint.
    pub fn ws_endpoint(&self) -> String {
        if self.http.ws_allowed() {
            return format!("ws://{}{}", self.http.listen_addr(), self.http.ws_prefix());
        }
        format!("ws://{}{}", self.ws.listen_addr(), self.ws.ws_prefix())
    }

    /// Go `EventMux`.
    pub fn event_mux(&self) -> Arc<TypeMux> {
        self.eventmux.clone()
    }

    /// Go `OpenDatabase`: opens an existing database with the given name (or creates one if
    /// no previous can be found) from within the node's instance directory. If the node is
    /// ephemeral, a memory database is returned.
    pub fn open_database(&self, name: &str, cache: usize, handles: usize, namespace: &str, readonly: bool) -> Result<Arc<dyn quorum_ethdb::Database>, Error> {
        let mut inner = self.lock.lock().unwrap();
        if inner.state == State::Closed {
            return Err(Error::NodeStopped);
        }
        let db: Arc<dyn quorum_ethdb::Database> = if self.config.data_dir.is_empty() {
            rawdb::new_memory_database()
        } else {
            rawdb::new_level_db_database(self.resolve_path(name), cache, handles, namespace, readonly).map_err(|e| Error::Other(e.to_string()))?
        };
        self.track(&mut inner, db.clone());
        Ok(db)
    }

    /// Go `OpenDatabaseWithFreezer`.
    pub fn open_database_with_freezer(&self, name: &str, cache: usize, handles: usize, freezer: &str, namespace: &str, readonly: bool) -> Result<Arc<dyn quorum_ethdb::Database>, Error> {
        let mut inner = self.lock.lock().unwrap();
        if inner.state == State::Closed {
            return Err(Error::NodeStopped);
        }
        let db: Arc<dyn quorum_ethdb::Database> = if self.config.data_dir.is_empty() {
            rawdb::new_memory_database()
        } else {
            let root = self.resolve_path(name);
            let freezer = if freezer.is_empty() {
                Path::new(&root).join("ancient").to_string_lossy().into_owned()
            } else if !Path::new(freezer).is_absolute() {
                self.resolve_path(freezer)
            } else {
                freezer.to_string()
            };
            let db = rawdb::new_level_db_database_with_freezer(root, cache, handles, freezer, namespace, readonly).map_err(|e| Error::Other(e.to_string()))?;
            db as Arc<dyn quorum_ethdb::Database>
        };
        self.track(&mut inner, db.clone());
        Ok(db)
    }

    /// Go `wrapDatabase`: ensures the database will be auto-closed when Node is closed.
    fn track(&self, inner: &mut Inner, db: Arc<dyn quorum_ethdb::Database>) {
        inner.databases.push(db);
    }

    /// The Rust spelling of `closeTrackingDB.Close`: closes `db` and removes it from the set
    /// the node closes on shutdown, so a service closing its own database is not closed twice.
    pub fn close_database(&self, db: &Arc<dyn quorum_ethdb::Database>) -> Result<(), Error> {
        {
            let mut inner = self.lock.lock().unwrap();
            inner.databases.retain(|d| !Arc::ptr_eq(d, db));
        }
        db.close().map_err(|e| Error::Other(e.to_string()))
    }

    /// Go `ResolvePath`: the absolute path of a resource in the instance directory.
    pub fn resolve_path(&self, x: &str) -> String {
        self.config.resolve_path(x)
    }

    /// Go `GetSecuritySupports` (Quorum).
    #[allow(clippy::type_complexity)]
    pub fn get_security_supports(&self) -> Result<(Option<Arc<dyn TlsConfigurationSource>>, Option<Arc<dyn quorum_rpc::security::AuthenticationManager>>), Error> {
        let pm = self.plugin_manager();
        if pm.is_enabled(crate::plugin::SECURITY_PLUGIN_INTERFACE_NAME) {
            pm.security_supports()
        } else {
            log::info!("Security Plugin is not enabled");
            Ok((None, None))
        }
    }

    /// Go `IsPermissionEnabled` (Quorum).
    pub fn is_permission_enabled(&self) -> bool {
        self.config.is_permission_enabled()
    }

    /// Go `GetNodeKey` (Quorum).
    pub fn get_node_key(&self) -> quorum_crypto::PrivateKey {
        self.config.node_key()
    }

    /// Go `PluginManager` (Quorum).
    pub fn plugin_manager(&self) -> Arc<dyn PluginManager> {
        self.plugin_manager.lock().unwrap().clone()
    }

    /// Go `SetPluginManager` (Quorum).
    pub fn set_plugin_manager(&self, pm: Arc<dyn PluginManager>) {
        *self.plugin_manager.lock().unwrap() = pm;
    }

    /// Go `Lifecycle` (Quorum): the registered lifecycle of a specific type.
    pub fn lifecycle<T: Lifecycle>(&self) -> Result<Arc<T>, Error> {
        let inner = self.lock.lock().unwrap();
        for l in &inner.lifecycles {
            if let Ok(t) = l.clone().as_any().downcast::<T>() {
                return Ok(t);
            }
        }
        Err(Error::ServiceUnknown)
    }

    pub(crate) fn self_arc(&self) -> Option<Arc<Node>> {
        self.me.upgrade()
    }

    /// The handle of the node's own tokio runtime. [`Node::start`] and [`Node::close`] are
    /// blocking calls that drive it; they must not be called from inside another tokio
    /// runtime (a `#[tokio::test]`, an async `main`, an RPC handler): use
    /// `tokio::task::spawn_blocking` or a plain thread for them there. Services that need to
    /// spawn tasks use this handle.
    pub fn runtime_handle(&self) -> tokio::runtime::Handle {
        self.handle.clone()
    }
}

fn port_u16(p: i64) -> Result<u16, Error> {
    u16::try_from(p).map_err(|_| Error::Other(format!("invalid port {}", p)))
}

impl Drop for Node {
    fn drop(&mut self) {
        if let Some(rt) = self.rt.lock().unwrap().take() {
            rt.shutdown_background();
        }
    }
}
