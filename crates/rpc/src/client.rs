//! Port of `rpc/client.go` plus the Quorum additions (`WithHTTPCredentials`,
//! `WithPSIProvider`, `WithPSI`).
//!
//! The Go client is a goroutine (`dispatch`) that owns the connection state and talks to the
//! calling goroutines over unbuffered channels. Here all the channels of that loop are folded
//! into one ordered event queue ([`Event`]); the ordering guarantee of the queue gives the
//! same "request is registered before its response can be read" property the Go channels
//! provide. The Go write lock (`reqInit`/`reqSent`) is the `send_lock` mutex.

use crate::codec::Codec;
use crate::context::Context;
use crate::error::{ContextError, Error};
use crate::handler::{Handler, RequestOp};
use crate::http::HttpConn;
use crate::json::{error_message, go_marshal, write_batch, Message, SUBSCRIBE_METHOD_SUFFIX, VSN};
use crate::security::{encode_psi, HttpCredentialsProviderFunc, PsiProviderFunc};
use crate::service::{Service, ServiceRegistry};
use crate::subscription::{random_id_generator, ClientSubscription, IdGen};
use futures_util::future::BoxFuture;
use quorum_types::PrivateStateIdentifier;
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;

/// Go `defaultDialTimeout`: used if the context has no deadline.
pub const DEFAULT_DIAL_TIMEOUT: Duration = Duration::from_secs(10);
/// Go `subscribeTimeout`: overall timeout of eth_subscribe and rpc_modules calls.
pub const SUBSCRIBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Go `reconnectFunc`: dials a new connection.
pub type ReconnectFn = Arc<dyn Fn(Context) -> BoxFuture<'static, Result<Arc<dyn Codec>, Error>> + Send + Sync>;

/// Go `BatchElem`: an element in a batch request.
pub struct BatchElem {
    pub method: String,
    /// The JSON array of arguments (`None` sends no `params`).
    pub args: Option<Vec<u8>>,
    /// Set to the raw JSON of the result when the server returned one.
    pub result: Option<Vec<u8>>,
    /// Set if the server returns an error for this request. It is not set for I/O errors.
    pub error: Option<Error>,
}

impl BatchElem {
    pub fn new<A: Serialize>(method: &str, args: A) -> Result<BatchElem, Error> {
        Ok(BatchElem { method: method.to_string(), args: encode_params(&args)?, result: None, error: None })
    }

    /// Unmarshals the result (Go: the `Result` pointer of the element).
    pub fn result_as<T: DeserializeOwned>(&self) -> Result<T, Error> {
        match &self.result {
            Some(r) => serde_json::from_slice(r).map_err(|e| Error::Other(e.to_string())),
            None => Err(Error::NoResult),
        }
    }
}

/// Marshals call arguments (a tuple, array or slice) to a JSON array; `()` sends no `params`
/// (Go: a nil `args` slice).
pub fn encode_params<A: Serialize + ?Sized>(args: &A) -> Result<Option<Vec<u8>>, Error> {
    let enc = go_marshal(args).map_err(Error::Other)?;
    if enc == b"null" {
        return Ok(None);
    }
    if enc.first() != Some(&b'[') {
        return Err(Error::Other("json: call arguments must serialize to an array".to_string()));
    }
    Ok(Some(enc))
}

pub(crate) enum Event {
    /// A caller took the write lock and registers its request (Go `reqInit`).
    Init(Arc<RequestOp>),
    /// The write finished (Go `reqSent`).
    Sent(Option<Error>),
    /// The call timed out (Go `reqTimeout`).
    Timeout(Arc<RequestOp>),
    /// A caller dialed a new connection (Go `reconnected`).
    Reconnected(Arc<dyn Codec>),
    /// Go `close`.
    Close,
    /// Go `readOp`, tagged with the generation of the connection it was read from.
    Read { gen: u64, msgs: Vec<Message>, batch: bool },
    /// Go `readErr`.
    ReadErr { gen: u64, err: Error },
}

struct Shared {
    write_conn: Mutex<Option<Arc<dyn Codec>>>,
    closing: CancellationToken,
    did_close: CancellationToken,
}

pub struct ClientInner {
    idgen: IdGen,
    pub(crate) is_http: bool,
    services: Arc<ServiceRegistry>,
    id_counter: AtomicU32,
    reconnect: Option<ReconnectFn>,
    shared: Arc<Shared>,
    http: Option<Arc<HttpConn>>,
    send_lock: AsyncMutex<()>,
    events: mpsc::UnboundedSender<Event>,
}

impl ClientInner {
    pub(crate) fn closing(&self) -> &CancellationToken {
        &self.shared.closing
    }

    pub(crate) fn send_timeout(&self, op: Arc<RequestOp>) {
        let _ = self.events.send(Event::Timeout(op));
    }
}

impl Drop for ClientInner {
    fn drop(&mut self) {
        if !self.is_http {
            let _ = self.events.send(Event::Close);
        }
    }
}

/// Go `Client`: a connection to an RPC server. Cloning shares the connection.
#[derive(Clone)]
pub struct Client {
    inner: Arc<ClientInner>,
}

struct ClientConn {
    codec: Arc<dyn Codec>,
    handler: Arc<Handler>,
}

impl ClientConn {
    async fn close(&self, err: Error, inflight: Option<&Arc<RequestOp>>) {
        self.handler.close(err, inflight).await;
        self.codec.close();
    }
}

impl Client {
    pub(crate) fn from_inner(inner: Arc<ClientInner>) -> Client {
        Client { inner }
    }

    pub(crate) fn weak(&self) -> Weak<ClientInner> {
        Arc::downgrade(&self.inner)
    }

    pub(crate) fn inner(&self) -> &Arc<ClientInner> {
        &self.inner
    }

    /// Go `newClient`: dials with `connect` and enriches the client with the PSI provider of
    /// the init context.
    pub async fn new_client(initctx: &Context, connect: ReconnectFn) -> Result<Client, Error> {
        let conn = connect(initctx.clone()).await?;
        let c = Client::init(conn, random_id_generator(), Arc::new(ServiceRegistry::new()), Some(connect), None);
        match initctx.psi_provider() {
            Some(p) => Ok(c.with_psi_provider(p)),
            None => Ok(c),
        }
    }

    /// Go `initClient`. Must be called from within a tokio runtime.
    pub(crate) fn init(
        conn: Arc<dyn Codec>,
        idgen: IdGen,
        services: Arc<ServiceRegistry>,
        reconnect: Option<ReconnectFn>,
        http: Option<Arc<HttpConn>>,
    ) -> Client {
        let is_http = conn.is_http_conn();
        let (tx, rx) = mpsc::unbounded_channel();
        let shared = Arc::new(Shared {
            write_conn: Mutex::new(Some(conn.clone())),
            closing: CancellationToken::new(),
            did_close: CancellationToken::new(),
        });
        let inner = Arc::new(ClientInner {
            idgen: idgen.clone(),
            is_http,
            services: services.clone(),
            id_counter: AtomicU32::new(0),
            reconnect,
            shared: shared.clone(),
            http,
            send_lock: AsyncMutex::new(()),
            events: tx.clone(),
        });
        if !is_http {
            let weak = Arc::downgrade(&inner);
            tokio::spawn(dispatch(weak, rx, tx, conn, idgen, services, shared));
        }
        Client { inner }
    }

    /// Go `RegisterName`: makes the methods of `svc` available to the server through reverse
    /// calls on this connection.
    pub fn register_name(&self, name: &str, svc: &Service) -> Result<(), Error> {
        self.inner.services.register_name(name, svc)
    }

    fn next_id(&self) -> Vec<u8> {
        let id = self.inner.id_counter.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
        let mut id_bytes = id.to_string().into_bytes();
        let conn = self.inner.shared.write_conn.lock().unwrap().clone();
        if let Some(conn) = conn {
            if let Some(provider) = conn.resolve().psi_provider {
                match provider(&Context::background()) {
                    Ok(psi) => id_bytes = encode_psi(&id_bytes, &psi),
                    Err(e) => log::warn!("Generate regular ID without PSI err={}", e),
                }
            }
        }
        id_bytes
    }

    /// Go `SupportedModules`: calls `rpc_modules`.
    pub async fn supported_modules(&self) -> Result<HashMap<String, String>, Error> {
        let (ctx, cancel) = Context::background().with_timeout(SUBSCRIBE_TIMEOUT);
        let res = self.call_context(&ctx, "rpc_modules", ()).await;
        cancel.cancel();
        res
    }

    /// Go `Close`: closes the client, aborting any in-flight requests.
    pub async fn close(&self) {
        if self.inner.is_http {
            return;
        }
        let _ = self.inner.events.send(Event::Close);
        self.inner.shared.did_close.cancelled().await;
    }

    /// Go `SetHeader`: adds a custom HTTP header to the client's requests. It has no effect
    /// for clients using another transport.
    pub fn set_header(&self, key: &str, value: &str) {
        if let Some(h) = &self.inner.http {
            h.set_header(key, value);
        }
    }

    /// Go `Call`.
    pub async fn call<R: DeserializeOwned, A: Serialize>(&self, method: &str, args: A) -> Result<R, Error> {
        self.call_context(&Context::background(), method, args).await
    }

    /// Go `CallContext`: if the context is canceled before the call has successfully
    /// returned, it returns immediately.
    pub async fn call_context<R: DeserializeOwned, A: Serialize>(
        &self,
        ctx: &Context,
        method: &str,
        args: A,
    ) -> Result<R, Error> {
        let raw = self.call_raw(ctx, method, encode_params(&args)?).await?;
        serde_json::from_slice(&raw).map_err(|e| Error::Other(e.to_string()))
    }

    /// `CallContext` returning the raw JSON text of the result.
    pub async fn call_raw(&self, ctx: &Context, method: &str, params: Option<Vec<u8>>) -> Result<Vec<u8>, Error> {
        let msg = self.new_message(method, params);
        let id = msg.id.clone().expect("ids are always set");
        let op = RequestOp::new(vec![id], None);
        if self.inner.is_http {
            self.send_http(ctx, &op, &msg).await?;
        } else {
            self.send(ctx, &op, msg.to_json()).await?;
        }
        // dispatch has accepted the request and will close the channel when it quits.
        match op.wait(ctx, &self.inner).await? {
            None => Err(Error::ClientQuit),
            Some(resp) => {
                if let Some(e) = resp.error {
                    return Err(Error::Rpc(e));
                }
                match resp.result {
                    Some(r) if !r.is_empty() => Ok(r),
                    _ => Err(Error::NoResult),
                }
            }
        }
    }

    /// Go `BatchCall`.
    pub async fn batch_call(&self, b: &mut [BatchElem]) -> Result<(), Error> {
        self.batch_call_context(&Context::background(), b).await
    }

    /// Go `BatchCallContext`: it only returns errors that occurred while sending the request.
    /// Errors specific to a request are reported through `BatchElem::error`. Batch calls may
    /// not be executed atomically on the server side.
    pub async fn batch_call_context(&self, ctx: &Context, b: &mut [BatchElem]) -> Result<(), Error> {
        let msgs: Vec<Message> = b.iter().map(|e| self.new_message(&e.method, e.args.clone())).collect();
        let ids: Vec<Vec<u8>> = msgs.iter().map(|m| m.id.clone().expect("ids are always set")).collect();
        let op = RequestOp::new(ids, None);

        let mut err = if self.inner.is_http {
            self.send_batch_http(ctx, &op, &msgs).await
        } else {
            self.send(ctx, &op, write_batch(&msgs)).await
        };

        // Wait for all responses to come back.
        let mut answered = vec![false; b.len()];
        let mut n = 0;
        while n < b.len() && err.is_ok() {
            let resp = match op.wait(ctx, &self.inner).await {
                Ok(Some(r)) => r,
                Ok(None) => {
                    // The HTTP server answered with fewer messages than requested.
                    for (i, a) in answered.iter().enumerate() {
                        if !a {
                            b[i].error = Some(Error::NoResult);
                        }
                    }
                    break;
                }
                Err(e) => {
                    err = Err(e);
                    break;
                }
            };
            n += 1;
            // Find the element corresponding to this response.
            let idx = match msgs.iter().position(|m| m.id == resp.id) {
                Some(i) => i,
                None => continue,
            };
            answered[idx] = true;
            let elem = &mut b[idx];
            if let Some(e) = resp.error {
                elem.error = Some(Error::Rpc(e));
                continue;
            }
            match resp.result {
                Some(r) if !r.is_empty() => elem.result = Some(r),
                _ => elem.error = Some(Error::NoResult),
            }
        }
        err
    }

    /// Go `Notify`: sends a notification, i.e. a method call that doesn't expect a response.
    pub async fn notify<A: Serialize>(&self, ctx: &Context, method: &str, args: A) -> Result<(), Error> {
        let op = RequestOp::new(Vec::new(), None);
        let mut msg = self.new_message(method, encode_params(&args)?);
        msg.id = None;
        if self.inner.is_http {
            return self.send_http(ctx, &op, &msg).await;
        }
        self.send(ctx, &op, msg.to_json()).await
    }

    /// Go `EthSubscribe`.
    pub async fn eth_subscribe<T, A>(&self, ctx: &Context, channel: mpsc::Sender<T>, args: A) -> Result<ClientSubscription, Error>
    where
        T: DeserializeOwned + Send + 'static,
        A: Serialize,
    {
        self.subscribe(ctx, "eth", channel, args).await
    }

    /// Go `ShhSubscribe` (deprecated).
    pub async fn shh_subscribe<T, A>(&self, ctx: &Context, channel: mpsc::Sender<T>, args: A) -> Result<ClientSubscription, Error>
    where
        T: DeserializeOwned + Send + 'static,
        A: Serialize,
    {
        self.subscribe(ctx, "shh", channel, args).await
    }

    /// Go `Subscribe`: calls `<namespace>_subscribe` with the given arguments, registering a
    /// subscription. Server notifications are sent to `channel`; its element type must match
    /// the type of the content returned by the subscription.
    ///
    /// The context cancels the RPC request that sets up the subscription but has no effect on
    /// the subscription after `subscribe` has returned. Slow subscribers are dropped
    /// eventually: the client buffers up to 20000 notifications before considering the
    /// subscriber dead and delivering `Error::SubscriptionQueueOverflow` on `err()`.
    pub async fn subscribe<T, A>(
        &self,
        ctx: &Context,
        namespace: &str,
        channel: mpsc::Sender<T>,
        args: A,
    ) -> Result<ClientSubscription, Error>
    where
        T: DeserializeOwned + Send + 'static,
        A: Serialize,
    {
        if self.inner.is_http {
            return Err(Error::NotificationsUnsupported);
        }
        let msg = self.new_message(&format!("{}{}", namespace, SUBSCRIBE_METHOD_SUFFIX), encode_params(&args)?);
        let sub = ClientSubscription::new(self, namespace, channel);
        let op = RequestOp::new(vec![msg.id.clone().expect("ids are always set")], Some(sub.core.clone()));

        // Send the subscription request. The arrival and validity of the response is
        // signaled through the op.
        self.send(ctx, &op, msg.to_json()).await?;
        op.wait(ctx, &self.inner).await?;
        Ok(sub)
    }

    /// Go `newMessage`: `None` params prevent sending `"params":null`.
    fn new_message(&self, method: &str, params: Option<Vec<u8>>) -> Message {
        Message { version: VSN.to_string(), id: Some(self.next_id()), method: method.to_string(), params, ..Default::default() }
    }

    /// Go `send`: registers `op` with the dispatch loop, then sends the payload on the
    /// connection. If sending fails, `op` is deregistered.
    async fn send(&self, ctx: &Context, op: &Arc<RequestOp>, payload: Vec<u8>) -> Result<(), Error> {
        let guard = tokio::select! {
            g = self.inner.send_lock.lock() => g,
            _ = ctx.done() => {
                // This can happen if the client is overloaded or unable to keep up with
                // subscription notifications.
                return Err(Error::Context(ctx.err().unwrap_or(ContextError::Canceled)));
            }
            _ = self.inner.shared.closing.cancelled() => return Err(Error::ClientQuit),
        };
        if self.inner.events.send(Event::Init(op.clone())).is_err() {
            return Err(Error::ClientQuit);
        }
        let res = self.write(ctx, &payload).await;
        let _ = self.inner.events.send(Event::Sent(res.as_ref().err().cloned()));
        drop(guard);
        res
    }

    /// Go `write`: writes to the connection, reconnecting once when the previous write
    /// failed.
    async fn write(&self, ctx: &Context, payload: &[u8]) -> Result<(), Error> {
        let mut retry = false;
        loop {
            let mut conn = self.inner.shared.write_conn.lock().unwrap().clone();
            if conn.is_none() {
                // The previous write failed. Try to establish a new connection.
                self.reconnect(ctx).await?;
                conn = self.inner.shared.write_conn.lock().unwrap().clone();
            }
            let conn = match conn {
                Some(c) => c,
                None => return Err(Error::Dead),
            };
            match conn.write_json(ctx, payload).await {
                Ok(()) => return Ok(()),
                Err(e) => {
                    *self.inner.shared.write_conn.lock().unwrap() = None;
                    if retry {
                        return Err(e);
                    }
                    retry = true;
                }
            }
        }
    }

    async fn reconnect(&self, ctx: &Context) -> Result<(), Error> {
        let reconnect = match &self.inner.reconnect {
            Some(f) => f.clone(),
            None => return Err(Error::Dead),
        };
        let (ctx, cancel) = if ctx.deadline().is_none() { ctx.with_timeout(DEFAULT_DIAL_TIMEOUT) } else { ctx.with_cancel() };
        let res = reconnect(ctx).await;
        cancel.cancel();
        let newconn = match res {
            Ok(c) => c,
            Err(e) => {
                log::trace!("RPC client reconnect failed err={}", e);
                return Err(e);
            }
        };
        if self.inner.events.send(Event::Reconnected(newconn.clone())).is_err() {
            newconn.close();
            return Err(Error::ClientQuit);
        }
        *self.inner.shared.write_conn.lock().unwrap() = Some(newconn);
        Ok(())
    }

    /// Go `sendHTTP`.
    async fn send_http(&self, ctx: &Context, op: &Arc<RequestOp>, msg: &Message) -> Result<(), Error> {
        let hc = self.inner.http.as_ref().expect("http client has a connection");
        let body = hc.do_request(ctx, msg.to_json()).await?;
        let respmsg = crate::json::decode_single_message(&body)?;
        op.send(respmsg);
        Ok(())
    }

    /// Go `sendBatchHTTP`.
    async fn send_batch_http(&self, ctx: &Context, op: &Arc<RequestOp>, msgs: &[Message]) -> Result<(), Error> {
        let hc = self.inner.http.as_ref().expect("http client has a connection");
        let body = hc.do_request(ctx, write_batch(msgs)).await?;
        let respmsgs = crate::json::decode_message_array(&body)?;
        for m in respmsgs {
            op.send(m);
        }
        // No further responses are coming for an HTTP batch.
        op.close();
        Ok(())
    }

    /// Quorum `WithHTTPCredentials`: secures HTTP requests with an authorization header. It
    /// does nothing if the transport is not HTTP.
    pub fn with_http_credentials(&self, provider: HttpCredentialsProviderFunc) -> Client {
        if let Some(h) = &self.inner.http {
            h.set_credentials_provider(provider);
        }
        self.clone()
    }

    /// Quorum `WithPSIProvider`: enriches the connection with a provider to obtain the PSI
    /// before making a call.
    pub fn with_psi_provider(&self, provider: PsiProviderFunc) -> Client {
        if let Some(h) = &self.inner.http {
            h.set_psi_provider(provider.clone());
        }
        let conn = self.inner.shared.write_conn.lock().unwrap().clone();
        if let Some(conn) = conn {
            if !conn.is_http_conn() {
                let mut sc = conn.resolve();
                sc.psi_provider = Some(provider);
                conn.configure(sc);
            }
        }
        self.clone()
    }

    /// Quorum `WithPSI`: enriches the connection with a fixed PSI value.
    pub fn with_psi(&self, psi: PrivateStateIdentifier) -> Client {
        self.with_psi_provider(Arc::new(move |_| Ok(psi.clone())))
    }
}

/// Go `Dial`.
pub async fn dial(rawurl: &str) -> Result<Client, Error> {
    dial_context(&Context::background(), rawurl).await
}

/// Go `DialContext`: creates a new RPC client for the given URL. The supported schemes are
/// "http", "https", "ws", "wss" and "stdio"; a path without a scheme is a unix socket. The
/// context cancels or times out the initial connection establishment only.
pub async fn dial_context(ctx: &Context, rawurl: &str) -> Result<Client, Error> {
    let scheme = url_scheme(rawurl)?;
    match scheme.as_str() {
        "http" | "https" => crate::http::dial_http(rawurl).await,
        "ws" | "wss" => crate::websocket::dial_websocket(ctx, rawurl, "").await,
        "stdio" => crate::ipc::dial_stdio(ctx).await,
        "" => crate::ipc::dial_ipc(ctx, rawurl).await,
        s => Err(Error::Other(format!("no known transport for URL scheme {}", crate::error::go_quote(s)))),
    }
}

/// The lower-cased scheme of `url.Parse(raw)`.
pub(crate) fn url_scheme(raw: &str) -> Result<String, Error> {
    for (i, c) in raw.char_indices() {
        match c {
            'a'..='z' | 'A'..='Z' => {}
            '0'..='9' | '+' | '-' | '.' => {
                if i == 0 {
                    return Ok(String::new());
                }
            }
            ':' => {
                if i == 0 {
                    return Err(Error::Other(format!("parse {}: missing protocol scheme", crate::error::go_quote(raw))));
                }
                return Ok(raw[..i].to_ascii_lowercase());
            }
            _ => return Ok(String::new()),
        }
    }
    Ok(String::new())
}

fn new_client_conn(
    codec: Arc<dyn Codec>,
    weak: &Weak<ClientInner>,
    idgen: &IdGen,
    services: &Arc<ServiceRegistry>,
) -> ClientConn {
    let handler = Handler::new(&Context::background(), codec.clone(), idgen.clone(), services.clone(), weak.clone(), None, true);
    ClientConn { codec, handler }
}

/// Go `read`: decodes RPC messages from a codec, feeding them into dispatch.
async fn read_loop(codec: Arc<dyn Codec>, gen: u64, events: mpsc::UnboundedSender<Event>) {
    loop {
        match codec.read_batch().await {
            Ok((msgs, batch)) => {
                if events.send(Event::Read { gen, msgs, batch }).is_err() {
                    return;
                }
            }
            Err(err) => {
                if let Error::Syntax(_) = &err {
                    let m = error_message(&Error::parse_error(err.to_string()));
                    let _ = codec.write_json(&Context::background(), &m.to_json()).await;
                }
                let _ = events.send(Event::ReadErr { gen, err });
                return;
            }
        }
    }
}

/// Go `dispatch`: the main loop of the client. It sends read messages to waiting calls and
/// subscription notifications to registered subscriptions.
async fn dispatch(
    weak: Weak<ClientInner>,
    mut rx: mpsc::UnboundedReceiver<Event>,
    tx: mpsc::UnboundedSender<Event>,
    codec: Arc<dyn Codec>,
    idgen: IdGen,
    services: Arc<ServiceRegistry>,
    shared: Arc<Shared>,
) {
    let mut last_op: Option<Arc<RequestOp>> = None;
    let mut conn = new_client_conn(codec.clone(), &weak, &idgen, &services);
    let mut reading = true;
    let mut gen: u64 = 0;

    // Spawn the initial read loop.
    tokio::spawn(read_loop(codec, gen, tx.clone()));

    while let Some(ev) = rx.recv().await {
        match ev {
            Event::Close => break,

            // Read path:
            Event::Read { gen: g, msgs, batch } => {
                if g != gen {
                    continue;
                }
                if batch {
                    conn.handler.handle_batch(msgs);
                } else if let Some(m) = msgs.into_iter().next() {
                    conn.handler.handle_msg(m);
                }
            }
            Event::ReadErr { gen: g, err } => {
                if g != gen {
                    continue;
                }
                log::debug!("RPC connection read error err={}", err);
                conn.close(err, last_op.as_ref()).await;
                reading = false;
                *shared.write_conn.lock().unwrap() = None;
            }

            // Reconnect:
            Event::Reconnected(newcodec) => {
                log::debug!("RPC client reconnected reading={} conn={}", reading, newcodec.remote_addr());
                if reading {
                    // Closing the handler terminates all waiting requests except for
                    // last_op, which is transferred to the new handler. Late messages of the
                    // previous connection are dropped by the generation check.
                    conn.close(Error::ClientReconnected, last_op.as_ref()).await;
                }
                gen += 1;
                tokio::spawn(read_loop(newcodec.clone(), gen, tx.clone()));
                reading = true;
                conn = new_client_conn(newcodec, &weak, &idgen, &services);
                // Re-register the in-flight request on the new handler because that's where
                // it will be sent.
                if let Some(op) = &last_op {
                    conn.handler.add_request_op(op);
                }
            }

            // Send path:
            Event::Init(op) => {
                last_op = Some(op.clone());
                conn.handler.add_request_op(&op);
            }
            Event::Sent(err) => {
                if err.is_some() {
                    // Remove response handlers for the last send. When the read loop goes
                    // down, it will signal all other current operations.
                    if let Some(op) = &last_op {
                        conn.handler.remove_request_op(op);
                    }
                }
                last_op = None;
            }
            Event::Timeout(op) => conn.handler.remove_request_op(&op),
        }
    }

    shared.closing.cancel();
    if reading {
        conn.close(Error::ClientQuit, None).await;
    }
    shared.did_close.cancel();
}
