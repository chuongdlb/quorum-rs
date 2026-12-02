//! Port of `rpc/subscription.go`: subscription IDs, the server side `Notifier` and
//! `Subscription`, and the client side `ClientSubscription`.

use crate::client::{Client, ClientInner};
use crate::error::Error;
use crate::handler::Handler;
use crate::json::{go_compact, go_marshal, write_go_string, Message, NOTIFICATION_METHOD_SUFFIX, UNSUBSCRIBE_METHOD_SUFFIX, VSN};
use futures_util::future::BoxFuture;
use serde::{Serialize, Serializer};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, Weak};
use tokio::sync::{mpsc, watch, Mutex as AsyncMutex};
use tokio_util::sync::CancellationToken;

/// A generator of subscription IDs.
pub type IdGen = Arc<dyn Fn() -> String + Send + Sync>;

/// Go `maxClientSubscriptionBuffer`: subscriptions are removed when the subscriber cannot
/// keep up and this many notifications are queued.
pub const MAX_CLIENT_SUBSCRIPTION_BUFFER: usize = 20000;

/// Go `encodeID`: hex without leading zeros (IDs are RPC quantities), `0x0` if empty.
pub fn encode_id(b: &[u8]) -> String {
    let mut s = String::with_capacity(2 + b.len() * 2);
    for byte in b {
        s.push_str(&format!("{:02x}", byte));
    }
    let trimmed = s.trim_start_matches('0');
    if trimmed.is_empty() {
        "0x0".to_string()
    } else {
        format!("0x{}", trimmed)
    }
}

/// Go `randomIDGenerator`: 16 random bytes encoded with [`encode_id`].
pub fn random_id_generator() -> IdGen {
    let mut seed = [0u8; 8];
    let mut state: u64 = if getrandom::getrandom(&mut seed).is_ok() {
        u64::from_be_bytes(seed)
    } else {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos() as u64).unwrap_or(1)
    };
    if state == 0 {
        state = 0x9e3779b97f4a7c15;
    }
    let state = Mutex::new(state);
    Arc::new(move || {
        let mut st = state.lock().unwrap();
        let mut id = [0u8; 16];
        for chunk in id.chunks_mut(8) {
            // splitmix64
            *st = st.wrapping_add(0x9e3779b97f4a7c15);
            let mut z = *st;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
            z ^= z >> 31;
            chunk.copy_from_slice(&z.to_be_bytes());
        }
        encode_id(&id)
    })
}

/// Go `sequentialIDGenerator` of the test service: IDs 0x1, 0x2, ...
pub fn sequential_id_generator() -> IdGen {
    let counter = Mutex::new(0u64);
    Arc::new(move || {
        let mut c = counter.lock().unwrap();
        *c += 1;
        encode_id(&c.to_be_bytes())
    })
}

/// Go `NewID`: a new, random ID.
pub fn new_id() -> String {
    static GLOBAL: std::sync::OnceLock<IdGen> = std::sync::OnceLock::new();
    GLOBAL.get_or_init(random_id_generator)()
}

#[derive(Clone, Debug, PartialEq)]
enum SubState {
    Open,
    /// The client sent an unsubscribe request (Go: `err` channel closed).
    Unsubscribed,
    /// The connection closed with an error (Go: error sent, then channel closed).
    Closed(Error),
}

/// Go `Subscription`: created by a notifier and tied to it. The callback returns it to the
/// server which sends its ID to the client.
#[derive(Clone)]
pub struct Subscription {
    pub id: String,
    pub(crate) namespace: String,
    state: Arc<watch::Sender<SubState>>,
}

impl Subscription {
    fn new(id: String, namespace: String) -> Subscription {
        let (tx, _rx) = watch::channel(SubState::Open);
        Subscription { id, namespace, state: Arc::new(tx) }
    }

    /// Go `Err()`: resolves when the subscription ends. `None` means the client sent an
    /// unsubscribe request; `Some(err)` that the connection was closed with `err`.
    pub async fn err(&self) -> Option<Error> {
        let mut rx = self.state.subscribe();
        loop {
            match &*rx.borrow_and_update() {
                SubState::Open => {}
                SubState::Unsubscribed => return None,
                SubState::Closed(e) => return Some(e.clone()),
            }
            if rx.changed().await.is_err() {
                return None;
            }
        }
    }

    pub(crate) fn unsubscribe(&self) {
        self.state.send_replace(SubState::Unsubscribed);
    }

    pub(crate) fn close(&self, err: Error) {
        self.state.send_replace(SubState::Closed(err));
    }
}

/// Go `MarshalJSON`: a subscription marshals as its ID.
impl Serialize for Subscription {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.id)
    }
}

struct NotifierState {
    sub: Option<Subscription>,
    buffer: Vec<Vec<u8>>,
    call_returned: bool,
    activated: bool,
}

/// Go `Notifier`: tied to an RPC connection that supports subscriptions. Server callbacks
/// use the notifier to send notifications.
pub struct Notifier {
    h: Arc<Handler>,
    namespace: String,
    state: AsyncMutex<NotifierState>,
}

impl Notifier {
    pub(crate) fn new(h: Arc<Handler>, namespace: String) -> Notifier {
        Notifier {
            h,
            namespace,
            state: AsyncMutex::new(NotifierState { sub: None, buffer: Vec::new(), call_returned: false, activated: false }),
        }
    }

    /// Go `CreateSubscription`: returns a new subscription that is coupled to the RPC
    /// connection. By default subscriptions are inactive and notifications are buffered until
    /// the subscription is marked as active. This is done by the RPC server after the
    /// subscription ID is sent to the client.
    ///
    /// Panics when called twice or after the subscribe call returned (like Go); the call
    /// handler turns the panic into the error "method handler crashed".
    pub async fn create_subscription(&self) -> Subscription {
        let mut st = self.state.lock().await;
        if st.sub.is_some() {
            panic!("can't create multiple subscriptions with Notifier");
        } else if st.call_returned {
            panic!("can't create subscription after subscribe call has returned");
        }
        let sub = Subscription::new((self.h.idgen)(), self.namespace.clone());
        st.sub = Some(sub.clone());
        sub
    }

    /// Go `Notify`: sends a notification to the client with the given data as payload. If an
    /// error occurs the error is returned.
    pub async fn notify<T: Serialize + ?Sized>(&self, id: &str, data: &T) -> Result<(), Error> {
        let enc = go_marshal(data).map_err(Error::Other)?;
        let mut st = self.state.lock().await;
        match &st.sub {
            None => panic!("can't Notify before subscription is created"),
            Some(s) if s.id != id => panic!("Notify with wrong ID"),
            _ => {}
        }
        if st.activated {
            let sub = st.sub.clone().expect("checked above");
            return self.send(&sub, &enc).await;
        }
        st.buffer.push(enc);
        Ok(())
    }

    /// Go `Closed`: resolves when the RPC connection is closed.
    pub async fn closed(&self) {
        self.h.conn.closed().cancelled().await
    }

    /// Go `takeSubscription`: no subscription can be created after this call.
    pub(crate) async fn take_subscription(&self) -> Option<Subscription> {
        let mut st = self.state.lock().await;
        st.call_returned = true;
        st.sub.clone()
    }

    /// Go `activate`: called after the subscription ID was sent to the client.
    pub(crate) async fn activate(&self) -> Result<(), Error> {
        let mut st = self.state.lock().await;
        let buffer = std::mem::take(&mut st.buffer);
        if let Some(sub) = st.sub.clone() {
            for data in buffer {
                self.send(&sub, &data).await?;
            }
        }
        st.activated = true;
        Ok(())
    }

    async fn send(&self, sub: &Subscription, data: &[u8]) -> Result<(), Error> {
        let mut params = Vec::with_capacity(data.len() + 48);
        params.extend_from_slice(b"{\"subscription\":");
        write_go_string(&mut params, &sub.id);
        if !data.is_empty() {
            params.extend_from_slice(b",\"result\":");
            go_compact(&mut params, data);
        }
        params.push(b'}');
        let msg = Message {
            version: VSN.to_string(),
            method: format!("{}{}", self.namespace, NOTIFICATION_METHOD_SUFFIX),
            params: Some(params),
            ..Default::default()
        };
        self.h.conn.write_json(&crate::context::Context::background(), &msg.to_json()).await
    }
}

enum Quit {
    Unsubscribed,
    Err(Error),
}

/// Shared state of a [`ClientSubscription`], referenced by the connection handler.
pub(crate) struct ClientSubCore {
    pub(crate) client: Weak<ClientInner>,
    pub(crate) namespace: String,
    pub(crate) subid: Mutex<String>,
    in_tx: mpsc::UnboundedSender<Vec<u8>>,
    quit_tx: mpsc::UnboundedSender<Quit>,
    forward_done: CancellationToken,
    unsub_done: CancellationToken,
    err_tx: Mutex<Option<mpsc::Sender<Option<Error>>>>,
    err_rx: AsyncMutex<mpsc::Receiver<Option<Error>>>,
    unsub_once: AsyncMutex<bool>,
    runner: Mutex<Option<BoxFuture<'static, ()>>>,
}

impl ClientSubCore {
    /// Go `deliver`: called by the client's message dispatcher to send a notification value.
    pub(crate) fn deliver(&self, result: Vec<u8>) -> bool {
        if self.forward_done.is_cancelled() {
            return false;
        }
        self.in_tx.send(result).is_ok()
    }

    /// Go `close`: called by the client's message dispatcher when the connection is closed.
    pub(crate) fn close(&self, err: Error) {
        let _ = self.quit_tx.send(Quit::Err(err));
    }

    /// Starts the forwarding loop (Go `go sub.run()`).
    pub(crate) fn start(&self) {
        if let Some(f) = self.runner.lock().unwrap().take() {
            tokio::spawn(f);
        }
    }
}

/// Go `ClientSubscription`: a subscription established through the client's `subscribe`.
#[derive(Clone)]
pub struct ClientSubscription {
    pub(crate) core: Arc<ClientSubCore>,
}

impl ClientSubscription {
    /// Creates the subscription and its forwarding loop for notification values of type `T`
    /// that are sent to `channel`.
    pub(crate) fn new<T>(client: &Client, namespace: &str, channel: mpsc::Sender<T>) -> ClientSubscription
    where
        T: serde::de::DeserializeOwned + Send + 'static,
    {
        let (in_tx, in_rx) = mpsc::unbounded_channel();
        let (quit_tx, quit_rx) = mpsc::unbounded_channel();
        let (err_tx, err_rx) = mpsc::channel(1);
        let core = Arc::new(ClientSubCore {
            client: client.weak(),
            namespace: namespace.to_string(),
            subid: Mutex::new(String::new()),
            in_tx,
            quit_tx,
            forward_done: CancellationToken::new(),
            unsub_done: CancellationToken::new(),
            err_tx: Mutex::new(Some(err_tx)),
            err_rx: AsyncMutex::new(err_rx),
            unsub_once: AsyncMutex::new(false),
            runner: Mutex::new(None),
        });
        let c2 = core.clone();
        *core.runner.lock().unwrap() = Some(Box::pin(run(c2, channel, in_rx, quit_rx)));
        ClientSubscription { core }
    }

    /// The server-assigned subscription ID.
    pub fn id(&self) -> String {
        self.core.subid.lock().unwrap().clone()
    }

    /// Go `Err()`: the intended use is to schedule resubscription when the client connection
    /// is closed unexpectedly. The outer `Option` is `None` once the channel is closed (after
    /// `unsubscribe`); the inner one is the error value sent: `None` if `close` was called on
    /// the underlying client and no other error occurred.
    pub async fn err(&self) -> Option<Option<Error>> {
        self.core.err_rx.lock().await.recv().await
    }

    /// Go `Unsubscribe`: unsubscribes the notification and closes the error channel. It can
    /// safely be called more than once.
    pub async fn unsubscribe(&self) {
        let mut once = self.core.unsub_once.lock().await;
        if *once {
            return;
        }
        *once = true;
        let _ = self.core.quit_tx.send(Quit::Unsubscribed);
        self.core.unsub_done.cancelled().await;
        // close(sub.err)
        self.core.err_tx.lock().unwrap().take();
    }
}

/// Go `run`: the forwarding loop of the subscription.
async fn run<T>(
    core: Arc<ClientSubCore>,
    channel: mpsc::Sender<T>,
    in_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    quit_rx: mpsc::UnboundedReceiver<Quit>,
) where
    T: serde::de::DeserializeOwned + Send + 'static,
{
    let (unsubscribe, err) = forward(&channel, in_rx, quit_rx).await;

    // The client's dispatch loop won't be able to execute the unsubscribe call if it is
    // blocked in deliver() or close(). Closing forward_done unblocks them.
    core.forward_done.cancel();

    // Call the unsubscribe method on the server.
    if unsubscribe {
        let _ = request_unsubscribe(&core).await;
    }

    // Send the error.
    if let Some(mut err) = err {
        if err == Error::ClientQuit {
            // ErrClientQuit gets here when Client.Close is called. This is reported as a nil
            // error because it's not an error, but we can't close sub.err here.
            let sender = core.err_tx.lock().unwrap().clone();
            if let Some(tx) = sender {
                let _ = tx.send(None).await;
            }
        } else {
            let sender = core.err_tx.lock().unwrap().clone();
            if let Some(tx) = sender {
                err = match err {
                    e => e,
                };
                let _ = tx.send(Some(err)).await;
            }
        }
    }
    core.unsub_done.cancel();
}

async fn request_unsubscribe(core: &ClientSubCore) -> Result<(), Error> {
    let subid = core.subid.lock().unwrap().clone();
    let method = format!("{}{}", core.namespace, UNSUBSCRIBE_METHOD_SUFFIX);
    match core.client.upgrade() {
        Some(inner) => Client::from_inner(inner).call::<serde::de::IgnoredAny, _>(&method, (subid,)).await.map(|_| ()),
        None => Ok(()),
    }
}

/// Go `forward`: takes in RPC notifications and sends them on the subscription channel.
async fn forward<T>(
    channel: &mpsc::Sender<T>,
    mut in_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    mut quit_rx: mpsc::UnboundedReceiver<Quit>,
) -> (bool, Option<Error>)
where
    T: serde::de::DeserializeOwned + Send + 'static,
{
    let mut buffer: VecDeque<T> = VecDeque::new();
    loop {
        if buffer.is_empty() {
            // Idle, omit send case.
            tokio::select! {
                q = quit_rx.recv() => return on_quit(q),
                v = in_rx.recv() => match v {
                    Some(raw) => {
                        match serde_json::from_slice::<T>(&raw) {
                            Ok(val) => buffer.push_back(val),
                            Err(e) => return (true, Some(Error::Other(e.to_string()))),
                        }
                    }
                    None => return (false, None),
                },
            }
        } else {
            // Non-empty buffer, send the first queued item.
            tokio::select! {
                q = quit_rx.recv() => return on_quit(q),
                v = in_rx.recv() => match v {
                    Some(raw) => {
                        match serde_json::from_slice::<T>(&raw) {
                            Ok(val) => {
                                if buffer.len() == MAX_CLIENT_SUBSCRIPTION_BUFFER {
                                    return (true, Some(Error::SubscriptionQueueOverflow));
                                }
                                buffer.push_back(val);
                            }
                            Err(e) => return (true, Some(Error::Other(e.to_string()))),
                        }
                    }
                    None => return (false, None),
                },
                permit = channel.reserve() => match permit {
                    Ok(p) => {
                        if let Some(front) = buffer.pop_front() {
                            p.send(front);
                        }
                    }
                    // The receiver is gone: stop and unsubscribe on the server.
                    Err(_) => return (true, None),
                },
            }
        }
    }
}

fn on_quit(q: Option<Quit>) -> (bool, Option<Error>) {
    match q {
        // Exiting because Unsubscribe was called, unsubscribe on server.
        Some(Quit::Unsubscribed) => (true, None),
        Some(Quit::Err(e)) => (false, Some(e)),
        None => (false, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_id_trims_leading_zeros() {
        assert_eq!(encode_id(&[0, 0, 0, 0, 0, 0, 0, 1]), "0x1");
        assert_eq!(encode_id(&[0, 0]), "0x0");
        assert_eq!(encode_id(&[0x0a, 0xff]), "0xaff");
    }

    /// Port of Go `TestNewID`.
    #[test]
    fn new_id_shape() {
        for _ in 0..100 {
            let id = new_id();
            assert!(id.starts_with("0x"), "invalid ID prefix, want '0x...', got {id}");
            let id = &id[2..];
            assert!(!id.is_empty() && id.len() <= 32, "invalid ID length {}", id.len());
            assert!(id.bytes().all(|c| c.is_ascii_hexdigit()), "unexpected byte in {id}");
        }
    }

    #[test]
    fn sequential_ids() {
        let g = sequential_id_generator();
        assert_eq!(g(), "0x1");
        assert_eq!(g(), "0x2");
    }
}
