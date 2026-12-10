//! Port of `rpc/server.go`, `rpc/inproc.go` and `rpc/endpoints.go` (plus the Quorum
//! protected-server additions).

use crate::client::{Client, ReconnectFn};
use crate::codec::{Codec, StreamCodec};
use crate::context::{Context, HttpMeta};
use crate::error::Error;
use crate::handler::Handler;
use crate::json::error_message;
use crate::security::{AuthenticationManager, DisabledAuthenticationManager};
use crate::service::{Service, ServiceRegistry};
use crate::subscription::{random_id_generator, IdGen};
use crate::types::Api;
use async_trait::async_trait;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

/// Go `MetadataApi`.
pub const METADATA_API: &str = "rpc";

/// Go `Server`: an RPC server.
pub struct Server {
    pub(crate) services: Arc<ServiceRegistry>,
    idgen: IdGen,
    run: AtomicBool,
    codecs: Mutex<HashMap<u64, Arc<dyn Codec>>>,
    next_codec: AtomicU64,

    // Quorum
    // The implementation would authenticate the token coming from a request
    authentication_manager: Mutex<Arc<dyn AuthenticationManager>>,
    is_multitenant: AtomicBool,
}

impl Server {
    /// Go `NewServer`: a new server instance with no registered handlers except the `rpc`
    /// metadata service.
    pub fn new() -> Server {
        let services = Arc::new(ServiceRegistry::new());
        let server = Server {
            services: services.clone(),
            idgen: random_id_generator(),
            run: AtomicBool::new(true),
            codecs: Mutex::new(HashMap::new()),
            next_codec: AtomicU64::new(0),
            authentication_manager: Mutex::new(Arc::new(DisabledAuthenticationManager)),
            is_multitenant: AtomicBool::new(false),
        };
        // Register the default service providing meta information about the RPC service such
        // as the services and methods it offers.
        let weak: Weak<ServiceRegistry> = Arc::downgrade(&services);
        let rpc_service = Service::named("*rpc.RPCService").method("modules", move || {
            // Modules returns the list of RPC services with their version number.
            let mut modules = BTreeMap::new();
            if let Some(reg) = weak.upgrade() {
                for name in reg.names() {
                    modules.insert(name, "1.0".to_string());
                }
            }
            Ok::<_, Error>(modules)
        });
        server.register_name(METADATA_API, &rpc_service).expect("the rpc service registers");
        server
    }

    /// Quorum `NewProtectedServer`: creates a server protected by `auth_manager` that
    /// indicates whether multitenancy is supported.
    pub fn new_protected(auth_manager: Option<Arc<dyn AuthenticationManager>>, is_multitenant: bool) -> Server {
        let server = Server::new();
        if let Some(m) = auth_manager {
            *server.authentication_manager.lock().unwrap() = m;
        }
        server.is_multitenant.store(is_multitenant, Ordering::SeqCst);
        server
    }

    /// The service registry of the server.
    pub fn services(&self) -> &ServiceRegistry {
        &self.services
    }

    /// Go `RegisterName`: adds the methods and subscriptions of `svc` under `name`.
    pub fn register_name(&self, name: &str, svc: &Service) -> Result<(), Error> {
        self.services.register_name(name, svc)
    }

    /// Registers the service of an [`Api`] under its namespace.
    pub fn register_api(&self, api: &Api) -> Result<(), Error> {
        self.register_name(&api.namespace, &api.service)
    }

    /// Replaces the generator of subscription IDs (Go tests assign `server.idgen`).
    pub fn set_id_generator(&mut self, idgen: IdGen) {
        self.idgen = idgen;
    }

    /// Replaces the authentication manager (Go tests assign `server.authenticationManager`).
    pub fn set_authentication_manager(&self, m: Arc<dyn AuthenticationManager>) {
        *self.authentication_manager.lock().unwrap() = m;
    }

    /// Quorum `EnableMultitenancy`.
    pub fn enable_multitenancy(&self, b: bool) {
        self.is_multitenant.store(b, Ordering::SeqCst);
    }

    pub(crate) fn is_multitenant(&self) -> bool {
        self.is_multitenant.load(Ordering::SeqCst)
    }

    pub(crate) fn authentication_manager(&self) -> Arc<dyn AuthenticationManager> {
        self.authentication_manager.lock().unwrap().clone()
    }

    /// Go `ServeCodec`: reads incoming requests from `codec`, calls the appropriate callback
    /// and writes the response back using the same codec. It blocks until the codec is closed
    /// or the server is stopped. In either case the codec is closed.
    pub async fn serve_codec(&self, codec: Arc<dyn Codec>) {
        struct CloseOnDrop(Arc<dyn Codec>);
        impl Drop for CloseOnDrop {
            fn drop(&mut self) {
                self.0.close();
            }
        }
        let _close = CloseOnDrop(codec.clone());

        // Don't serve if server is stopped.
        if !self.run.load(Ordering::SeqCst) {
            return;
        }

        // Add the codec to the set so it can be closed by Stop.
        let key = self.next_codec.fetch_add(1, Ordering::SeqCst);
        self.codecs.lock().unwrap().insert(key, codec.clone());
        struct Remove<'a>(&'a Server, u64);
        impl Drop for Remove<'_> {
            fn drop(&mut self) {
                self.0.codecs.lock().unwrap().remove(&self.1);
            }
        }
        let _remove = Remove(self, key);
        // Stop may have been called between the check and the insertion.
        if !self.run.load(Ordering::SeqCst) {
            return;
        }

        let c = Client::init(codec.clone(), self.idgen.clone(), self.services.clone(), None, None);
        codec.closed().cancelled().await;
        c.close().await;
    }

    /// Go `serveSingleRequest`: reads and processes a single RPC request from the given
    /// codec. This is used to serve HTTP connections. Subscriptions and reverse calls are
    /// not allowed in this mode.
    pub(crate) async fn serve_single_request(&self, meta: Arc<HttpMeta>, codec: Arc<dyn Codec>) {
        // Don't serve if server is stopped.
        if !self.run.load(Ordering::SeqCst) {
            return;
        }
        // The request context is canceled when this future is dropped (the HTTP connection
        // went away).
        let (root, cancel) = Context::background().with_cancel();
        struct CancelOnDrop(crate::context::CancelFunc);
        impl Drop for CancelOnDrop {
            fn drop(&mut self) {
                self.0.cancel();
            }
        }
        let _guard = CancelOnDrop(cancel);

        let h = Handler::new(&root, codec.clone(), self.idgen.clone(), self.services.clone(), Weak::new(), Some(meta), false);
        match codec.read_batch().await {
            Err(err) => {
                if err != Error::Eof {
                    let m = error_message(&Error::invalid_message("parse error"));
                    let _ = codec.write_json(&root, &m.to_json()).await;
                }
            }
            Ok((mut reqs, batch)) => {
                if batch {
                    h.handle_batch(reqs);
                } else {
                    h.handle_msg(reqs.remove(0));
                }
            }
        }
        h.close(Error::Eof, None).await;
    }

    /// Go `Stop`: stops reading new requests, then closes all codecs which will cancel
    /// pending requests and subscriptions.
    pub fn stop(&self) {
        if self.run.swap(false, Ordering::SeqCst) {
            log::debug!("RPC server shutting down");
            let codecs: Vec<Arc<dyn Codec>> = self.codecs.lock().unwrap().values().cloned().collect();
            for c in codecs {
                c.close();
            }
        }
    }

    /// Go `ServeListener`: accepts connections on `l`, serving JSON-RPC on them.
    pub async fn serve_listener<L: Listener>(self: &Arc<Self>, l: &L) -> Result<(), Error> {
        loop {
            match l.accept().await {
                Ok(codec) => {
                    log::trace!("Accepted RPC connection conn={}", codec.remote_addr());
                    let s = self.clone();
                    tokio::spawn(async move { s.serve_codec(codec).await });
                }
                Err(e) if is_temporary_error(&e) => {
                    log::warn!("RPC accept error err={}", e);
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                Err(e) => return Err(Error::Io(e.to_string())),
            }
        }
    }

    /// Go `DialInProc`: attaches an in-process connection to the given RPC server.
    pub async fn dial_inproc(self: &Arc<Self>) -> Client {
        let server = self.clone();
        let connect: ReconnectFn = Arc::new(move |_ctx| {
            let server = server.clone();
            Box::pin(async move {
                let (p1, p2) = tokio::io::duplex(1 << 16);
                let srv_codec: Arc<dyn Codec> = Arc::new(StreamCodec::from_stream(p1, ""));
                tokio::spawn(async move { server.serve_codec(srv_codec).await });
                Ok(Arc::new(StreamCodec::from_stream(p2, "")) as Arc<dyn Codec>)
            })
        });
        Client::new_client(&Context::background(), connect).await.expect("in-process dial cannot fail")
    }
}

impl Default for Server {
    fn default() -> Self {
        Server::new()
    }
}

/// Go `netutil.IsTemporaryError`.
pub fn is_temporary_error(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::*;
    if matches!(e.kind(), Interrupted | WouldBlock | TimedOut | ConnectionReset | ConnectionAborted) {
        return true;
    }
    matches!(e.raw_os_error(), Some(c) if c == libc::EMFILE || c == libc::ENFILE)
}

/// What `ServeListener` accepts connections from (Go `net.Listener`).
#[async_trait]
pub trait Listener: Send + Sync {
    async fn accept(&self) -> std::io::Result<Arc<dyn Codec>>;
}

#[async_trait]
impl Listener for tokio::net::UnixListener {
    async fn accept(&self) -> std::io::Result<Arc<dyn Codec>> {
        let (s, _) = tokio::net::UnixListener::accept(self).await?;
        Ok(Arc::new(StreamCodec::from_unix(s)))
    }
}

#[async_trait]
impl Listener for tokio::net::TcpListener {
    async fn accept(&self) -> std::io::Result<Arc<dyn Codec>> {
        let (s, _) = tokio::net::TcpListener::accept(self).await?;
        Ok(Arc::new(StreamCodec::from_tcp(s)))
    }
}

/// Go `StartIPCEndpoint`: starts an IPC endpoint serving `apis` on a new server. The accept
/// loop runs on a spawned task until the listener is dropped or the returned server stopped.
pub async fn start_ipc_endpoint(
    ipc_endpoint: &str,
    apis: &[Api],
) -> Result<(Arc<crate::ipc::IpcListener>, Arc<Server>), Error> {
    // Register all the APIs exposed by the services.
    let handler = Arc::new(Server::new());
    let mut registered: Vec<&str> = Vec::new();
    for api in apis {
        if let Err(e) = handler.register_name(&api.namespace, &api.service) {
            log::info!("IPC registration failed namespace={} error={}", api.namespace, e);
            return Err(e);
        }
        if !registered.contains(&api.namespace.as_str()) {
            registered.push(&api.namespace);
        }
    }
    log::debug!("IPCs registered namespaces={}", registered.join(","));
    // All APIs registered, start the IPC listener.
    let listener = Arc::new(crate::ipc::ipc_listen(ipc_endpoint)?);
    let (l, h) = (listener.clone(), handler.clone());
    tokio::spawn(async move {
        let _ = h.serve_listener(&*l).await;
    });
    Ok((listener, handler))
}
