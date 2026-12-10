//! Minimal port of `event.TypeMux` (the node's event multiplexer): typed posts to typed
//! subscribers.

use std::any::{Any, TypeId};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Mutex;

type Boxed = std::sync::Arc<dyn Any + Send + Sync>;

#[derive(Default)]
pub struct TypeMux {
    subs: Mutex<Vec<(TypeId, Sender<Boxed>)>>,
}

impl TypeMux {
    pub fn new() -> TypeMux {
        TypeMux::default()
    }

    /// Go `Subscribe` for a single event type.
    pub fn subscribe<T: Any + Send + Sync>(&self) -> Receiver<std::sync::Arc<dyn Any + Send + Sync>> {
        let (tx, rx) = channel();
        self.subs.lock().unwrap().push((TypeId::of::<T>(), tx));
        rx
    }

    /// Go `Post`: delivers `event` to every subscriber of its type.
    pub fn post<T: Any + Send + Sync>(&self, event: T) {
        let ev: Boxed = std::sync::Arc::new(event);
        let mut subs = self.subs.lock().unwrap();
        subs.retain(|(t, tx)| *t != TypeId::of::<T>() || tx.send(ev.clone()).is_ok());
    }
}

/// Go `rpc.InProcServerReadyEvent`.
#[derive(Debug, Clone, Copy)]
pub struct InProcServerReadyEvent;
