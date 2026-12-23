//! Port of `accounts/manager.go`.

use crate::error::Error;
use crate::event::{Feed, Subscription};
use crate::url::parse_url;
use crate::{Account, Backend, Wallet, WalletEvent, WalletEventType};
use quorum_common::Address;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::JoinHandle;

/// Go `Config`: the account manager's global configuration.
#[derive(Clone, Debug, Default)]
pub struct Config {
    /// Whether account unlocking in insecure environment is allowed.
    pub insecure_unlock_allowed: bool,
}

struct State {
    wallets: Vec<Arc<dyn Wallet>>,
}

/// Go `Manager`: an overarching account manager that can communicate with various backends
/// for signing transactions.
pub struct Manager {
    config: Config,
    backends: Vec<Arc<dyn Backend>>,
    updaters: Mutex<Vec<Arc<dyn Subscription>>>,
    state: Arc<RwLock<State>>,
    feed: Arc<Feed<WalletEvent>>,
    /// Keeps the notification channel open while the manager is alive; dropped by `close` so
    /// the update loop blocks in `recv` (no polling) and wakes up immediately at shutdown.
    updates_keepalive: Mutex<Option<SyncSender<WalletEvent>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Manager {
    /// Go `NewManager`: creates a generic account manager to sign transaction via various
    /// supported backends.
    pub fn new(config: Config, backends: Vec<Arc<dyn Backend>>) -> Manager {
        // Retrieve the initial list of wallets from the backends and sort by URL
        let mut wallets: Vec<Arc<dyn Wallet>> = Vec::new();
        for b in &backends {
            merge(&mut wallets, b.wallets());
        }
        // Subscribe to wallet notifications from all backends
        let (updates_tx, updates_rx) = sync_channel::<WalletEvent>((4 * backends.len()).max(1));
        let subs: Vec<Arc<dyn Subscription>> = backends.iter().map(|b| b.subscribe(updates_tx.clone())).collect();
        let state = Arc::new(RwLock::new(State { wallets }));
        let feed = Arc::new(Feed::new());
        let keepalive = updates_tx.clone();
        let thread = {
            let (state, feed) = (state.clone(), feed.clone());
            std::thread::spawn(move || update_loop(state, feed, updates_rx))
        };
        Manager {
            config,
            backends,
            updaters: Mutex::new(subs),
            state,
            feed,
            updates_keepalive: Mutex::new(Some(keepalive)),
            thread: Mutex::new(Some(thread)),
        }
    }

    /// Go `Close`: terminates the account manager's internal notification processes.
    pub fn close(&self) -> Result<(), Error> {
        // Drop our own sender and all backend subscriptions so the notification channel closes
        // and the blocked update loop returns at once (Go wakes it through the quit channel).
        let _ = self.updates_keepalive.lock().unwrap().take();
        for sub in self.updaters.lock().unwrap().drain(..) {
            sub.unsubscribe();
        }
        if let Some(t) = self.thread.lock().unwrap().take() {
            let _ = t.join();
        }
        Ok(())
    }

    /// Go `Config`.
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Go `Backends`: retrieves the backend(s) with the given concrete type.
    pub fn backends_of<T: 'static>(&self) -> Vec<Arc<dyn Backend>> {
        self.backends.iter().filter(|b| b.as_any().is::<T>()).cloned().collect()
    }

    /// Go `Backend`: locates the backend which contains the specified account.
    pub fn backend(&self, account: &Account) -> Result<Arc<dyn Backend>, Error> {
        for b in &self.backends {
            for w in b.wallets() {
                if w.contains(account) {
                    return Ok(b.clone());
                }
            }
        }
        Err(Error::UnknownWallet)
    }

    /// Go `Wallets`: returns all signer accounts registered under this account manager.
    pub fn wallets(&self) -> Vec<Arc<dyn Wallet>> {
        self.state.read().unwrap().wallets.clone()
    }

    /// Go `Wallet`: retrieves the wallet associated with a particular URL.
    pub fn wallet(&self, url: &str) -> Result<Arc<dyn Wallet>, Error> {
        let st = self.state.read().unwrap();
        let parsed = parse_url(url)?;
        for w in &st.wallets {
            if w.url() == parsed {
                return Ok(w.clone());
            }
        }
        Err(Error::UnknownWallet)
    }

    /// Go `Accounts`: returns all account addresses of all wallets within the account manager.
    pub fn accounts(&self) -> Vec<Address> {
        let st = self.state.read().unwrap();
        let mut addresses = Vec::new();
        for w in &st.wallets {
            for a in w.accounts() {
                addresses.push(a.address);
            }
        }
        addresses
    }

    /// Go `Find`: attempts to locate the wallet corresponding to a specific account.
    pub fn find(&self, account: &Account) -> Result<Arc<dyn Wallet>, Error> {
        let st = self.state.read().unwrap();
        for w in &st.wallets {
            if w.contains(account) {
                return Ok(w.clone());
            }
        }
        Err(Error::UnknownAccount)
    }

    /// Go `Subscribe`: creates an async subscription to receive notifications when the manager
    /// detects the arrival or departure of a wallet from any of its backends.
    pub fn subscribe(&self, sink: SyncSender<WalletEvent>) -> Arc<dyn Subscription> {
        self.feed.subscribe(sink)
    }
}

impl Drop for Manager {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

fn update_loop(state: Arc<RwLock<State>>, feed: Arc<Feed<WalletEvent>>, updates: Receiver<WalletEvent>) {
    // Blocks on the next event; the channel disconnects when `Manager::close` drops the
    // keep-alive sender and the backend subscriptions (Go's quit channel).
    while let Ok(event) = updates.recv() {
        {
            let mut st = state.write().unwrap();
            match event.kind {
                WalletEventType::Arrived => merge(&mut st.wallets, vec![event.wallet.clone()]),
                WalletEventType::Dropped => drop_wallets(&mut st.wallets, vec![event.wallet.clone()]),
                WalletEventType::Opened => {}
            }
        }
        feed.send(event);
    }
}

/// Go `merge`: inserts wallets into the URL-sorted slice.
fn merge(slice: &mut Vec<Arc<dyn Wallet>>, wallets: Vec<Arc<dyn Wallet>>) {
    for w in wallets {
        let url = w.url();
        let n = slice.partition_point(|x| x.url().cmp_url(&url) < 0);
        slice.insert(n, w);
    }
}

/// Go `drop`: removes the first wallet at (or after) each wallet's sorted position.
fn drop_wallets(slice: &mut Vec<Arc<dyn Wallet>>, wallets: Vec<Arc<dyn Wallet>>) {
    for w in wallets {
        let url = w.url();
        let n = slice.partition_point(|x| x.url().cmp_url(&url) < 0);
        if n == slice.len() {
            continue;
        }
        slice.remove(n);
    }
}
