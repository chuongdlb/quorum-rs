//! Port of `rpc/handler.go`: handles JSON-RPC messages of one connection.
//!
//! There is one handler per connection. Message handling never blocks indefinitely because
//! RPCs are processed on background tasks launched by the handler.

use crate::args::RpcArg;
use crate::client::{Client, ClientInner};
use crate::codec::Codec;
use crate::context::{CallContext, Context, HttpMeta};
use crate::error::Error;
use crate::json::{
    error_message, parse_positional_arguments, parse_subscription_name, security_error_message, ArgSpec, Message,
    NOTIFICATION_METHOD_SUFFIX,
};
use crate::security::{decode_psi, secure_call};
use crate::service::{Callback, ServiceRegistry};
use crate::subscription::{ClientSubCore, IdGen, Notifier, Subscription};
use futures_util::FutureExt;
use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use tokio::sync::{mpsc, Mutex as AsyncMutex, Notify};

/// Go `sync.WaitGroup` for call tasks.
#[derive(Default)]
pub(crate) struct WaitGroup {
    n: AtomicUsize,
    notify: Notify,
}

pub(crate) struct WgGuard(Arc<WaitGroup>);

impl Drop for WgGuard {
    fn drop(&mut self) {
        if self.0.n.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.0.notify.notify_waiters();
        }
    }
}

impl WaitGroup {
    pub(crate) fn add(self: &Arc<Self>) -> WgGuard {
        self.n.fetch_add(1, Ordering::SeqCst);
        WgGuard(self.clone())
    }

    pub(crate) async fn wait(&self) {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            // Register before checking so a concurrent final `drop` is not missed.
            notified.as_mut().enable();
            if self.n.load(Ordering::SeqCst) == 0 {
                return;
            }
            notified.await;
        }
    }
}

/// Go `requestOp`: an outgoing call waiting for its response(s).
pub(crate) struct RequestOp {
    pub(crate) ids: Vec<Vec<u8>>,
    err: Mutex<Option<Error>>,
    tx: Mutex<Option<mpsc::UnboundedSender<Message>>>,
    rx: AsyncMutex<mpsc::UnboundedReceiver<Message>>,
    pub(crate) sub: Option<Arc<ClientSubCore>>,
}

impl RequestOp {
    pub(crate) fn new(ids: Vec<Vec<u8>>, sub: Option<Arc<ClientSubCore>>) -> Arc<RequestOp> {
        let (tx, rx) = mpsc::unbounded_channel();
        Arc::new(RequestOp { ids, err: Mutex::new(None), tx: Mutex::new(Some(tx)), rx: AsyncMutex::new(rx), sub })
    }

    /// `op.resp <- msg`.
    pub(crate) fn send(&self, msg: Message) {
        if let Some(tx) = self.tx.lock().unwrap().as_ref() {
            let _ = tx.send(msg);
        }
    }

    /// `close(op.resp)`.
    pub(crate) fn close(&self) {
        self.tx.lock().unwrap().take();
    }

    pub(crate) fn set_err(&self, e: Error) {
        *self.err.lock().unwrap() = Some(e);
    }

    pub(crate) fn err(&self) -> Option<Error> {
        self.err.lock().unwrap().clone()
    }

    /// Go `requestOp.wait`. `Ok(None)` is a closed response channel without error.
    pub(crate) async fn wait(self: &Arc<Self>, ctx: &Context, c: &ClientInner) -> Result<Option<Message>, Error> {
        let mut rx = self.rx.lock().await;
        tokio::select! {
            biased;
            _ = ctx.done() => {
                // Send the timeout to dispatch so it can remove the request IDs.
                if !c.is_http {
                    c.send_timeout(self.clone());
                }
                Err(Error::Context(ctx.err().unwrap_or(crate::error::ContextError::Canceled)))
            }
            resp = rx.recv() => match resp {
                Some(m) => Ok(Some(m)),
                None => match self.err() {
                    Some(e) => Err(e),
                    None => Ok(None),
                },
            },
            // The dispatch loop has quit: a request registered after that (the event queue is
            // unbounded, unlike Go's unbuffered reqInit) would never be answered or closed.
            _ = c.closing().cancelled() => Err(Error::ClientQuit),
        }
    }
}

/// Go `callProc`.
pub(crate) struct CallProc {
    ctx: CallContext,
    notifiers: Vec<Arc<Notifier>>,
}

/// The built-in `*_unsubscribe` parameter (Go `rpc.ID`).
struct IdArg(String);

impl RpcArg for IdArg {
    fn decode(raw: &[u8]) -> Result<Self, String> {
        match raw.iter().find(|c| !matches!(c, b' ' | b'\t' | b'\r' | b'\n')) {
            Some(b'n') | None => Ok(IdArg(String::new())),
            Some(b'"') => Ok(IdArg(crate::json::unquote(raw))),
            Some(c) => Err(crate::args::type_error(crate::json::kind_name(*c), "rpc.ID")),
        }
    }
    fn go_type() -> String {
        "rpc.ID".into()
    }
}

struct HandlerState {
    resp_wait: HashMap<Vec<u8>, Arc<RequestOp>>,
    client_subs: HashMap<String, Arc<ClientSubCore>>,
}

/// Go `handler`.
pub struct Handler {
    reg: Arc<ServiceRegistry>,
    pub(crate) idgen: IdGen,
    pub(crate) conn: Arc<dyn Codec>,
    root: Context,
    root_cancel: crate::context::CancelFunc,
    pub(crate) allow_subscribe: bool,
    client: Weak<ClientInner>,
    http: Option<Arc<HttpMeta>>,
    state: Mutex<HandlerState>,
    server_subs: Mutex<HashMap<String, Subscription>>,
    call_wg: Arc<WaitGroup>,
}

impl Handler {
    /// Go `newHandler`. `client` is placed in call contexts for reverse calls.
    pub(crate) fn new(
        root: &Context,
        conn: Arc<dyn Codec>,
        idgen: IdGen,
        reg: Arc<ServiceRegistry>,
        client: Weak<ClientInner>,
        http: Option<Arc<HttpMeta>>,
        allow_subscribe: bool,
    ) -> Arc<Handler> {
        let (root, root_cancel) = root.with_cancel();
        Arc::new(Handler {
            reg,
            idgen,
            conn,
            root,
            root_cancel,
            allow_subscribe,
            client,
            http,
            state: Mutex::new(HandlerState { resp_wait: HashMap::new(), client_subs: HashMap::new() }),
            server_subs: Mutex::new(HashMap::new()),
            call_wg: Arc::new(WaitGroup::default()),
        })
    }

    /// Go `handleBatch`: executes all messages in a batch and writes the responses.
    pub(crate) fn handle_batch(self: &Arc<Self>, msgs: Vec<Message>) {
        // Emit error response for empty batches:
        if msgs.is_empty() {
            let h = self.clone();
            self.start_call_proc(move |cp| async move {
                let m = error_message(&Error::invalid_request("empty batch"));
                let _ = h.conn.write_json(cp.ctx.context(), &m.to_json()).await;
            });
            return;
        }

        // Handle non-call messages first:
        let mut calls = Vec::with_capacity(msgs.len());
        for msg in msgs {
            if !self.handle_immediate(&msg) {
                calls.push(msg);
            }
        }
        if calls.is_empty() {
            return;
        }
        // Process calls on a task because they may block indefinitely:
        let h = self.clone();
        self.start_call_proc(move |mut cp| async move {
            let mut answers = Vec::with_capacity(calls.len());
            for msg in &calls {
                if let Some(answer) = h.handle_call_msg(&mut cp, msg).await {
                    answers.push(answer);
                }
            }
            h.add_subscriptions(&cp.notifiers).await;
            if !answers.is_empty() {
                let _ = h.conn.write_json(cp.ctx.context(), &crate::json::write_batch(&answers)).await;
            }
            for n in &cp.notifiers {
                let _ = n.activate().await;
            }
        });
    }

    /// Go `handleMsg`: handles a single message.
    pub(crate) fn handle_msg(self: &Arc<Self>, msg: Message) {
        if self.handle_immediate(&msg) {
            return;
        }
        let h = self.clone();
        self.start_call_proc(move |mut cp| async move {
            let answer = h.handle_call_msg(&mut cp, &msg).await;
            h.add_subscriptions(&cp.notifiers).await;
            if let Some(answer) = answer {
                let _ = h.conn.write_json(cp.ctx.context(), &answer.to_json()).await;
            }
            for n in &cp.notifiers {
                let _ = n.activate().await;
            }
        });
    }

    /// Go `close`: cancels all requests except for `inflight` and waits for call tasks to
    /// shut down. The root context is canceled first so blocked callbacks observe the
    /// connection closing.
    pub(crate) async fn close(&self, err: Error, inflight: Option<&Arc<RequestOp>>) {
        self.cancel_all_requests(err.clone(), inflight);
        self.root_cancel.cancel();
        self.call_wg.wait().await;
        self.cancel_server_subscriptions(err);
    }

    /// Go `addRequestOp`.
    pub(crate) fn add_request_op(&self, op: &Arc<RequestOp>) {
        let mut st = self.state.lock().unwrap();
        for id in &op.ids {
            st.resp_wait.insert(id.clone(), op.clone());
        }
    }

    /// Go `removeRequestOp`: stops waiting for the given request IDs.
    pub(crate) fn remove_request_op(&self, op: &Arc<RequestOp>) {
        let mut st = self.state.lock().unwrap();
        for id in &op.ids {
            st.resp_wait.remove(id);
        }
    }

    /// Go `cancelAllRequests`: unblocks and removes pending requests and active
    /// subscriptions.
    fn cancel_all_requests(&self, err: Error, inflight: Option<&Arc<RequestOp>>) {
        let (ops, subs) = {
            let mut st = self.state.lock().unwrap();
            (std::mem::take(&mut st.resp_wait), std::mem::take(&mut st.client_subs))
        };
        let mut did_close: Vec<*const RequestOp> = Vec::new();
        if let Some(op) = inflight {
            did_close.push(Arc::as_ptr(op));
        }
        for (_id, op) in ops {
            let p = Arc::as_ptr(&op);
            if !did_close.contains(&p) {
                op.set_err(err.clone());
                op.close();
                did_close.push(p);
            }
        }
        for (_id, sub) in subs {
            sub.close(err.clone());
        }
    }

    async fn add_subscriptions(&self, nn: &[Arc<Notifier>]) {
        for n in nn {
            if let Some(sub) = n.take_subscription().await {
                self.server_subs.lock().unwrap().insert(sub.id.clone(), sub);
            }
        }
    }

    /// Go `cancelServerSubscriptions`: removes all subscriptions and closes their error
    /// channels.
    fn cancel_server_subscriptions(&self, err: Error) {
        let subs = std::mem::take(&mut *self.server_subs.lock().unwrap());
        for (_id, s) in subs {
            s.close(err.clone());
        }
    }

    /// Go `startCallProc`: runs `f` on a new task and tracks it in the wait group.
    fn start_call_proc<F, Fut>(self: &Arc<Self>, f: F)
    where
        F: FnOnce(CallProc) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let guard = self.call_wg.add();
        let (ctx, cancel) = self.root.with_cancel();
        let mut cctx = CallContext::new(ctx);
        cctx.client = self.client.upgrade().map(Client::from_inner);
        cctx.http = self.http.clone();
        tokio::spawn(async move {
            let _guard = guard;
            f(CallProc { ctx: cctx, notifiers: Vec::new() }).await;
            cancel.cancel();
        });
    }

    /// Go `handleImmediate`: executes non-call messages. Returns false if the message is a
    /// call or requires a reply.
    fn handle_immediate(&self, msg: &Message) -> bool {
        if msg.is_notification() {
            if msg.method.ends_with(NOTIFICATION_METHOD_SUFFIX) {
                self.handle_subscription_result(msg);
                return true;
            }
            false
        } else if msg.is_response() {
            self.handle_response(msg);
            true
        } else {
            false
        }
    }

    /// Go `handleSubscriptionResult`: processes subscription notifications.
    fn handle_subscription_result(&self, msg: &Message) {
        let params = match &msg.params {
            Some(p) => p,
            None => return,
        };
        let (id, result) = match parse_subscription_result(params) {
            Some(v) => v,
            None => {
                log::debug!("Dropping invalid subscription message");
                return;
            }
        };
        let sub = self.state.lock().unwrap().client_subs.get(&id).cloned();
        if let Some(sub) = sub {
            sub.deliver(result);
        }
    }

    /// Go `handleResponse`: processes method call responses.
    fn handle_response(&self, msg: &Message) {
        let id = msg.id.clone().unwrap_or_default();
        let op = self.state.lock().unwrap().resp_wait.remove(&id);
        let op = match op {
            Some(op) => op,
            None => {
                log::debug!("Unsolicited RPC response");
                return;
            }
        };
        // For normal responses, just forward the reply to Call/BatchCall.
        let sub = match &op.sub {
            None => {
                op.send(msg.clone());
                return;
            }
            Some(sub) => sub.clone(),
        };
        // For subscription responses, start the subscription if the server indicates
        // success. Subscribe gets unblocked in either case through the op.resp channel.
        if let Some(e) = &msg.error {
            op.set_err(Error::Rpc(e.clone()));
            op.close();
            return;
        }
        let result = msg.result.clone().unwrap_or_default();
        match <String as RpcArg>::decode(&result) {
            Ok(subid) => {
                *sub.subid.lock().unwrap() = subid.clone();
                sub.start();
                self.state.lock().unwrap().client_subs.insert(subid, sub);
            }
            Err(e) => op.set_err(Error::Other(e)),
        }
        op.close();
    }

    /// Go `handleCallMsg`: executes a call message and returns the answer.
    async fn handle_call_msg(self: &Arc<Self>, cp: &mut CallProc, msg: &Message) -> Option<Message> {
        if msg.is_notification() {
            self.handle_call(cp, msg).await;
            log::debug!("Served {}", msg.method);
            None
        } else if msg.is_call() {
            let resp = self.handle_call(cp, msg).await;
            match &resp.error {
                Some(e) => log::warn!("Served {} err={}", msg.method, e.message),
                None => log::debug!("Served {}", msg.method),
            }
            Some(resp)
        } else if msg.has_valid_id() {
            Some(msg.error_response(&Error::invalid_request("invalid request")))
        } else {
            Some(error_message(&Error::invalid_request("invalid request")))
        }
    }

    /// Go `handleCall` (with the Quorum authorization check before the actual processing).
    /// It populates the context with the pre-authenticated token and the PSI.
    async fn handle_call(self: &Arc<Self>, cp: &mut CallProc, msg: &Message) -> Message {
        let sec = self.conn.resolve();
        match secure_call(Some(&sec), &msg.method) {
            Err(e) => return security_error_message(msg, &e),
            Ok(sc) => {
                if let Some(t) = sc.preauthenticated_token {
                    cp.ctx.token = Some(t);
                }
                if let Some(psi) = sc.psi {
                    cp.ctx.psi = Some(psi);
                }
            }
        }
        // try to extract the PSI from the request ID if it is not already there in the
        // context. this is mainly to serve IPC and InProc transport
        if cp.ctx.psi.is_none() {
            cp.ctx.psi = Some(decode_psi(msg.id.as_deref()));
        }

        if msg.is_subscribe() {
            return self.handle_subscribe(cp, msg).await;
        }
        let callb: Arc<Callback> = if msg.is_unsubscribe() {
            self.unsubscribe_callback()
        } else {
            match self.reg.callback(&msg.method) {
                Some(c) => c,
                None => return msg.error_response(&Error::method_not_found(&msg.method)),
            }
        };
        let args = match parse_positional_arguments(msg.params.as_deref(), &callb.arg_specs) {
            Ok(a) => a,
            Err(e) => return msg.error_response(&Error::invalid_params(e)),
        };
        self.run_method(cp.ctx.clone(), msg, &callb, args).await
    }

    /// Go `handleSubscribe`: processes `*_subscribe` method calls.
    async fn handle_subscribe(self: &Arc<Self>, cp: &mut CallProc, msg: &Message) -> Message {
        if !self.allow_subscribe {
            return msg.error_response(&Error::NotificationsUnsupported);
        }

        // Subscription method name is first argument.
        let name = match parse_subscription_name(msg.params.as_deref()) {
            Ok(n) => n,
            Err(e) => return msg.error_response(&Error::invalid_params(e)),
        };
        let namespace = msg.namespace().to_string();
        let callb = match self.reg.subscription(&namespace, &name) {
            Some(c) => c,
            None => return msg.error_response(&Error::subscription_not_found(&namespace, &name)),
        };

        // Parse subscription name arg too, but remove it before calling the callback.
        let mut specs: Vec<ArgSpec> = Vec::with_capacity(callb.arg_specs.len() + 1);
        specs.push(crate::args::arg_spec::<String>());
        specs.extend(callb.arg_specs.iter().map(|s| ArgSpec { decode: s.decode, missing: s.missing }));
        let mut args = match parse_positional_arguments(msg.params.as_deref(), &specs) {
            Ok(a) => a,
            Err(e) => return msg.error_response(&Error::invalid_params(e)),
        };
        args.remove(0);

        // Install notifier in context so the subscription handler can find it.
        let n = Arc::new(Notifier::new(self.clone(), namespace));
        cp.notifiers.push(n.clone());
        let mut ctx = cp.ctx.clone();
        ctx.notifier = Some(n);

        self.run_method(ctx, msg, &callb, args).await
    }

    /// Go `runMethod`: runs the callback of an RPC method.
    async fn run_method(
        &self,
        mut ctx: CallContext,
        msg: &Message,
        callb: &Arc<Callback>,
        args: Vec<Box<dyn std::any::Any + Send>>,
    ) -> Message {
        // Quorum: pass the request ID to the method as part of the context.
        // (a notification has no id: Go's `&msg.ID` points to a nil `json.RawMessage`, whose string is empty)
        ctx.id = Some(Arc::new(msg.id.clone().unwrap_or_default()));
        match callb.call(ctx, &msg.method, args).await {
            Ok(result) => msg.response(result),
            Err(e) => msg.error_response(&e),
        }
    }

    /// The built-in callback of all `*_unsubscribe` calls (Go `h.unsubscribe`).
    fn unsubscribe_callback(self: &Arc<Self>) -> Arc<Callback> {
        let h = Arc::downgrade(self);
        Arc::new(Callback {
            arg_specs: vec![crate::args::arg_spec::<IdArg>()],
            is_subscribe: false,
            fun: Arc::new(move |_ctx, args| {
                let h = h.clone();
                async move {
                    let id = match args.into_iter().next().and_then(|a| a.downcast::<IdArg>().ok()) {
                        Some(i) => i.0,
                        None => return Err(Error::Other("argument type mismatch".to_string())),
                    };
                    let handler = h.upgrade().ok_or(Error::ClientQuit)?;
                    let s = handler.server_subs.lock().unwrap().remove(&id);
                    match s {
                        None => Err(Error::SubscriptionNotFound),
                        Some(s) => {
                            s.unsubscribe();
                            Ok(b"true".to_vec())
                        }
                    }
                }
                .boxed()
            }),
        })
    }
}

/// `json.Unmarshal(params, &subscriptionResult)`: the subscription ID and raw result.
fn parse_subscription_result(params: &[u8]) -> Option<(String, Vec<u8>)> {
    let i = crate::json::skip_ws(params, 0);
    if params.get(i) != Some(&b'{') {
        return None;
    }
    let mut id = String::new();
    let mut result = Vec::new();
    for (k, v) in crate::json::object_members(params) {
        let key = crate::json::unquote(k).to_ascii_lowercase();
        if key == "subscription" && v.first() == Some(&b'"') {
            id = crate::json::unquote(v);
        } else if key == "result" {
            result = v.to_vec();
        }
    }
    Some((id, result))
}
