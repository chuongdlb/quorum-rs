//! Small helpers standing in for Go libraries used by dnsdisc: `hashicorp/golang-lru`,
//! `golang.org/x/time/rate`, `golang.org/x/sync/singleflight` and `context`.

use super::error::Error;
use crate::util::Signal;
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::sync::Mutex;
use tokio::time::Instant;

/// A `context.Context`: a cancellation signal plus an optional deadline.
#[derive(Clone)]
pub struct Ctx {
    pub cancel: Signal,
    pub deadline: Option<Instant>,
}

impl Ctx {
    pub fn background() -> Ctx {
        Ctx { cancel: Signal::new(), deadline: None }
    }

    pub fn with_cancel(cancel: Signal) -> Ctx {
        Ctx { cancel, deadline: None }
    }

    /// Go `context.WithTimeout` (the cancellation signal is shared with the parent).
    pub fn with_timeout(&self, d: std::time::Duration) -> Ctx {
        let dl = Instant::now() + d;
        Ctx { cancel: self.cancel.clone(), deadline: Some(self.deadline.map_or(dl, |p| p.min(dl))) }
    }

    /// Go `ctx.Err()`.
    pub fn err(&self) -> Option<Error> {
        if self.cancel.is_fired() {
            Some(Error::Canceled)
        } else if self.deadline.map_or(false, |d| Instant::now() >= d) {
            Some(Error::DeadlineExceeded)
        } else {
            None
        }
    }

    /// Runs `fut` until it completes or the context is done.
    pub async fn run<T>(&self, fut: impl Future<Output = T>) -> Result<T, Error> {
        if let Some(e) = self.err() {
            return Err(e);
        }
        let deadline = self.deadline;
        tokio::select! {
            r = fut => Ok(r),
            _ = self.cancel.wait() => Err(Error::Canceled),
            _ = async {
                match deadline {
                    Some(d) => tokio::time::sleep_until(d).await,
                    None => std::future::pending::<()>().await,
                }
            } => Err(Error::DeadlineExceeded),
        }
    }
}

/// `golang-lru` `Cache`: a fixed-size LRU cache.
pub struct Lru<V> {
    cap: usize,
    tick: u64,
    map: HashMap<String, (V, u64)>,
    order: BTreeMap<u64, String>,
}

impl<V: Clone> Lru<V> {
    pub fn new(cap: usize) -> Lru<V> {
        assert!(cap > 0, "Must provide a positive size");
        Lru { cap, tick: 0, map: HashMap::new(), order: BTreeMap::new() }
    }

    /// Go `Get`: returns the value and marks it recently used.
    pub fn get(&mut self, key: &str) -> Option<V> {
        let (v, old) = self.map.get_mut(key)?;
        self.order.remove(old);
        self.tick += 1;
        *old = self.tick;
        self.order.insert(self.tick, key.to_string());
        Some(v.clone())
    }

    /// Go `Add`.
    pub fn add(&mut self, key: &str, value: V) {
        self.tick += 1;
        if let Some((_, old)) = self.map.remove(key) {
            self.order.remove(&old);
        }
        self.map.insert(key.to_string(), (value, self.tick));
        self.order.insert(self.tick, key.to_string());
        while self.map.len() > self.cap {
            let (&t, k) = self.order.iter().next().unwrap();
            let k = k.clone();
            self.order.remove(&t);
            self.map.remove(&k);
        }
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }
}

/// `x/time/rate` `Limiter` with Go's reservation arithmetic.
pub struct RateLimiter {
    limit: f64,
    burst: f64,
    state: Mutex<(f64, Instant)>, // tokens, last
}

impl RateLimiter {
    pub fn new(limit: f64, burst: u32) -> RateLimiter {
        RateLimiter { limit, burst: burst as f64, state: Mutex::new((burst as f64, Instant::now())) }
    }

    /// Go `Wait(ctx)` for one token: always reserves, then sleeps for the deficit.
    pub async fn wait(&self, ctx: &Ctx) -> Result<(), Error> {
        if let Some(e) = ctx.err() {
            return Err(e);
        }
        let (delay, ok) = {
            let mut st = self.state.lock().unwrap();
            let now = Instant::now();
            let elapsed = now.saturating_duration_since(st.1).as_secs_f64();
            let mut tokens = (st.0 + elapsed * self.limit).min(self.burst);
            tokens -= 1.0;
            let wait = if tokens < 0.0 { -tokens / self.limit } else { 0.0 };
            let delay = std::time::Duration::from_secs_f64(wait);
            let ok = ctx.deadline.map_or(true, |d| now + delay <= d);
            if ok {
                *st = (tokens, now);
            }
            (delay, ok)
        };
        if !ok {
            return Err(Error::Other("rate: Wait(n=1) would exceed context deadline".into()));
        }
        if delay.is_zero() {
            return Ok(());
        }
        ctx.run(tokio::time::sleep(delay)).await
    }
}

type Waiter<T> = tokio::sync::oneshot::Sender<Result<T, Error>>;

/// `x/sync/singleflight` `Group`: duplicate suppression of in-flight calls with the same key.
pub struct SingleFlight<T: Clone> {
    calls: Mutex<HashMap<String, Vec<Waiter<T>>>>,
}

impl<T: Clone> Default for SingleFlight<T> {
    fn default() -> Self {
        SingleFlight { calls: Mutex::new(HashMap::new()) }
    }
}

struct Leader<'a, T: Clone> {
    group: &'a SingleFlight<T>,
    key: &'a str,
    done: bool,
}

impl<T: Clone> Drop for Leader<'_, T> {
    fn drop(&mut self) {
        if !self.done {
            // The leader was cancelled: wake the followers with an error.
            let waiters = self.group.calls.lock().unwrap().remove(self.key).unwrap_or_default();
            for w in waiters {
                let _ = w.send(Err(Error::Canceled));
            }
        }
    }
}

impl<T: Clone> SingleFlight<T> {
    pub async fn run<F: Future<Output = Result<T, Error>>>(&self, key: &str, f: F) -> Result<T, Error> {
        let rx = {
            let mut calls = self.calls.lock().unwrap();
            match calls.get_mut(key) {
                Some(w) => {
                    let (tx, rx) = tokio::sync::oneshot::channel();
                    w.push(tx);
                    Some(rx)
                }
                None => {
                    calls.insert(key.to_string(), vec![]);
                    None
                }
            }
        };
        if let Some(rx) = rx {
            return rx.await.unwrap_or(Err(Error::Canceled));
        }
        let mut leader = Leader { group: self, key, done: false };
        let res = f.await;
        leader.done = true;
        let waiters = self.calls.lock().unwrap().remove(key).unwrap_or_default();
        for w in waiters {
            let _ = w.send(res.clone());
        }
        res
    }
}
