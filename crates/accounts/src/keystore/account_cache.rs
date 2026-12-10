//! Port of `accounts/keystore/account_cache.go` and `watch.go`.

use super::file_cache::FileCache;
use super::util::*;
use crate::{Account, Error, Url};
use quorum_common::Address;
use std::collections::HashMap;
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Go `minReloadInterval`: the minimum time between reloads when the watcher is not running.
const MIN_RELOAD_INTERVAL: Duration = Duration::from_secs(2);
/// Go `debounceDuration` of the watcher.
const DEBOUNCE_DURATION: Duration = Duration::from_millis(500);

/// Go `AmbiguousAddrError`: returned when attempting to unlock an address for which more
/// than one file exists.
#[derive(Debug, Clone)]
pub struct AmbiguousAddr {
    pub addr: Address,
    pub matches: Vec<Account>,
}

impl AmbiguousAddr {
    pub fn into_error(self) -> Error {
        let mut files = String::new();
        let n = self.matches.len();
        for (i, a) in self.matches.iter().enumerate() {
            files.push_str(&a.url.path);
            if i < n - 1 {
                files.push_str(", ");
            }
        }
        Error::AmbiguousAddr(files)
    }
}

struct Inner {
    /// All accounts, sorted by URL
    all: Vec<Account>,
    by_addr: HashMap<Address, Vec<Account>>,
    /// Next time a reload may happen (Go's `throttle` timer); None before the first reload
    throttle: Option<Instant>,
    notify: Option<SyncSender<()>>,
    watcher_starting: bool,
    watcher_running: bool,
    watcher_quit: Option<SyncSender<WatchMsg>>,
}

enum WatchMsg {
    Event,
    Quit,
}

/// Go `accountCache`: a live index of all accounts in the keystore.
pub struct AccountCache {
    keydir: String,
    inner: Mutex<Inner>,
    file_c: FileCache,
}

impl AccountCache {
    /// Go `newAccountCache`. Returns the cache and the channel that is signalled whenever
    /// the set of accounts changed on disk.
    pub fn new(keydir: &str) -> (Arc<AccountCache>, Receiver<()>) {
        let (tx, rx) = sync_channel(1);
        let ac = Arc::new(AccountCache {
            keydir: keydir.to_string(),
            inner: Mutex::new(Inner {
                all: Vec::new(),
                by_addr: HashMap::new(),
                throttle: None,
                notify: Some(tx),
                watcher_starting: false,
                watcher_running: false,
                watcher_quit: None,
            }),
            file_c: FileCache::default(),
        });
        (ac, rx)
    }

    pub fn keydir(&self) -> &str {
        &self.keydir
    }

    pub fn accounts(self: &Arc<Self>) -> Vec<Account> {
        self.maybe_reload();
        self.inner.lock().unwrap().all.clone()
    }

    pub fn has_address(self: &Arc<Self>, addr: &Address) -> bool {
        self.maybe_reload();
        self.inner.lock().unwrap().by_addr.get(addr).map_or(false, |v| !v.is_empty())
    }

    pub fn add(&self, new_account: Account) {
        let mut g = self.inner.lock().unwrap();
        let i = g.all.partition_point(|a| a.url.cmp_url(&new_account.url) < 0);
        if i < g.all.len() && g.all[i] == new_account {
            return;
        }
        g.all.insert(i, new_account.clone());
        g.by_addr.entry(new_account.address).or_default().push(new_account);
    }

    pub fn delete(&self, removed: &Account) {
        let mut g = self.inner.lock().unwrap();
        remove_account(&mut g.all, removed);
        remove_from_by_addr(&mut g, removed);
    }

    /// Go `deleteByFile`: removes an account referenced by the given path.
    pub fn delete_by_file(&self, path: &str) {
        let mut g = self.inner.lock().unwrap();
        let i = g.all.partition_point(|a| a.url.path.as_str() < path);
        if i < g.all.len() && g.all[i].url.path == path {
            let removed = g.all.remove(i);
            remove_from_by_addr(&mut g, &removed);
        }
    }

    /// Go `find`: the caller must hold no lock; this takes it.
    pub fn find(&self, a: &Account) -> Result<Account, Error> {
        let g = self.inner.lock().unwrap();
        self.find_locked(&g, a)
    }

    fn find_locked(&self, g: &Inner, a: &Account) -> Result<Account, Error> {
        let mut a = a.clone();
        // Limit search to address candidates if possible.
        let matches: &Vec<Account> = if a.address != Address::default() {
            match g.by_addr.get(&a.address) {
                Some(m) => m,
                None => &EMPTY,
            }
        } else {
            &g.all
        };
        if !a.url.path.is_empty() {
            // If only the basename is specified, complete the path.
            if !a.url.path.contains('/') {
                a.url.path = join_path(&self.keydir, &a.url.path);
            }
            for m in matches {
                if m.url == a.url {
                    return Ok(m.clone());
                }
            }
            if a.address == Address::default() {
                return Err(Error::NoMatch);
            }
        }
        match matches.len() {
            1 => Ok(matches[0].clone()),
            0 => Err(Error::NoMatch),
            _ => {
                let mut ms = matches.clone();
                ms.sort_by(|x, y| x.url.cmp_url(&y.url).cmp(&0));
                Err(AmbiguousAddr { addr: a.address, matches: ms }.into_error())
            }
        }
    }

    /// Go `maybeReload` followed by `find` under the lock (what `KeyStore.Find` does).
    pub fn find_reloading(self: &Arc<Self>, a: &Account) -> Result<Account, Error> {
        self.maybe_reload();
        self.find(a)
    }

    /// Go `maybeReload`.
    pub fn maybe_reload(self: &Arc<Self>) {
        {
            let mut g = self.inner.lock().unwrap();
            if g.watcher_running {
                return; // A watcher is running and will keep the cache up-to-date.
            }
            let now = Instant::now();
            match g.throttle {
                None => {}
                Some(until) if now >= until => {}
                Some(_) => return, // The cache was reloaded recently.
            }
            self.start_watcher(&mut g);
            g.throttle = Some(now + MIN_RELOAD_INTERVAL);
        }
        let _ = self.scan_accounts();
    }

    /// Go `close`.
    pub fn close(&self) {
        let quit = {
            let mut g = self.inner.lock().unwrap();
            g.throttle = None;
            g.notify = None;
            g.watcher_quit.take()
        };
        // sent without the lock: the watcher thread may need it while draining its queue
        if let Some(q) = quit {
            let _ = q.send(WatchMsg::Quit);
        }
    }

    /// Go `scanAccounts`: reads all files and updates the account index.
    pub fn scan_accounts(&self) -> Result<(), Error> {
        // Scan the entire folder metadata for file changes
        let (creates, deletes, updates) = match self.file_c.scan(&self.keydir) {
            Ok(v) => v,
            Err(e) => {
                log::debug!("Failed to reload keystore contents err={}", e);
                return Err(e);
            }
        };
        if creates.is_empty() && deletes.is_empty() && updates.is_empty() {
            return Ok(());
        }
        let read_account = |path: &str| -> Option<Account> {
            let data = match std::fs::read(path) {
                Ok(d) => d,
                Err(e) => {
                    log::trace!("Failed to open keystore file path={} err={}", path, e);
                    return None;
                }
            };
            // json.NewDecoder(buf).Decode(&key) with key struct{Address string `json:"address"`}
            let addr_str = match decode_address_field(&data) {
                Ok(a) => a,
                Err(e) => {
                    log::debug!("Failed to decode keystore key path={} err={}", path, e);
                    return None;
                }
            };
            let addr = Address::from_hex_lossy(&addr_str);
            if addr == Address::default() {
                log::debug!("Failed to decode keystore key path={} err=missing or zero address", path);
                return None;
            }
            Some(Account { address: addr, url: Url { scheme: super::KEYSTORE_SCHEME.into(), path: path.to_string() } })
        };
        let start = Instant::now();
        for p in &creates {
            if let Some(a) = read_account(p) {
                self.add(a);
            }
        }
        for p in &deletes {
            self.delete_by_file(p);
        }
        for p in &updates {
            self.delete_by_file(p);
            if let Some(a) = read_account(p) {
                self.add(a);
            }
        }
        let end = Instant::now();
        {
            let g = self.inner.lock().unwrap();
            if let Some(n) = &g.notify {
                match n.try_send(()) {
                    Ok(()) | Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {}
                }
            }
        }
        log::trace!("Handled keystore changes time={:?}", end - start);
        Ok(())
    }

    /// Go tests set `cache.watcher.running` to prevent reloads.
    #[cfg(test)]
    pub(crate) fn set_watcher_running_for_test(&self, running: bool) {
        self.inner.lock().unwrap().watcher_running = running;
    }

    // ---- watcher (watch.go) ----

    fn start_watcher(self: &Arc<Self>, g: &mut Inner) {
        if g.watcher_starting || g.watcher_running {
            return;
        }
        g.watcher_starting = true;
        let (tx, rx) = sync_channel::<WatchMsg>(10);
        g.watcher_quit = Some(tx.clone());
        let ac = Arc::downgrade(self);
        let keydir = self.keydir.clone();
        std::thread::spawn(move || watch_loop(ac, keydir, tx, rx));
    }

    fn set_watcher_state(&self, running: bool, starting: bool) {
        let mut g = self.inner.lock().unwrap();
        g.watcher_running = running;
        g.watcher_starting = starting;
    }
}

static EMPTY: Vec<Account> = Vec::new();

fn remove_from_by_addr(g: &mut Inner, removed: &Account) {
    let empty = {
        let ba = g.by_addr.entry(removed.address).or_default();
        remove_account(ba, removed);
        ba.is_empty()
    };
    if empty {
        g.by_addr.remove(&removed.address);
    }
}

/// Go `removeAccount`.
fn remove_account(slice: &mut Vec<Account>, elem: &Account) {
    if let Some(i) = slice.iter().position(|a| a == elem) {
        slice.remove(i);
    }
}

/// Decodes the first JSON value of a key file and returns its `address` string field.
fn decode_address_field(data: &[u8]) -> Result<String, Error> {
    let first = super::passphrase::first_json_value(data)?;
    let v = go_json_parse(first)?;
    match &v {
        serde_json::Value::Object(o) => match get_field(o, "address") {
            None | Some(serde_json::Value::Null) => Ok(String::new()),
            Some(serde_json::Value::String(s)) => Ok(s.clone()),
            Some(other) => Err(unmarshal_type_error(other, ".address", "string")),
        },
        serde_json::Value::Null => Ok(String::new()),
        other => Err(Error::Other(format!("json: cannot unmarshal {} into Go value of type struct {{ Address string \"json:\\\"address\\\"\" }}", json_kind(other)))),
    }
}

fn watch_loop(ac_weak: std::sync::Weak<AccountCache>, keydir: String, tx: SyncSender<WatchMsg>, rx: Receiver<WatchMsg>) {
    use notify::{RecursiveMode, Watcher};
    let reset = |running: bool| {
        if let Some(ac) = ac_weak.upgrade() {
            ac.set_watcher_state(running, running);
        }
    };
    let tx2 = tx.clone();
    let mut watcher = match notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if res.is_ok() {
            // buffered channel of 10 like Go: events are dropped when it is full (a rescan is pending anyway)
            let _ = tx2.try_send(WatchMsg::Event);
        }
    }) {
        Ok(w) => w,
        Err(e) => {
            log::trace!("Failed to watch keystore folder path={} err={}", keydir, e);
            reset(false);
            return;
        }
    };
    if let Err(e) = watcher.watch(std::path::Path::new(&keydir), RecursiveMode::NonRecursive) {
        log::trace!("Failed to watch keystore folder path={} err={}", keydir, e);
        reset(false);
        return;
    }
    log::trace!("Started watching keystore folder path={}", keydir);
    match ac_weak.upgrade() {
        Some(ac) => ac.set_watcher_state(true, true),
        None => return,
    }
    let mut rescan_deadline: Option<Instant> = None;
    loop {
        let wait = match rescan_deadline {
            Some(d) => d.saturating_duration_since(Instant::now()),
            None => Duration::from_secs(3600),
        };
        match rx.recv_timeout(wait) {
            Ok(WatchMsg::Quit) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(WatchMsg::Event) => {
                if rescan_deadline.is_none() {
                    rescan_deadline = Some(Instant::now() + DEBOUNCE_DURATION);
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                if rescan_deadline.is_some() {
                    match ac_weak.upgrade() {
                        Some(ac) => {
                            let _ = ac.scan_accounts();
                        }
                        None => break,
                    }
                    rescan_deadline = None;
                }
            }
        }
    }
    drop(watcher);
    log::trace!("Stopped watching keystore folder path={}", keydir);
    reset(false);
}
