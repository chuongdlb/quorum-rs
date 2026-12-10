//! Go `p2p/dnsdisc/client.go`: discovers nodes by querying DNS servers.

use super::error::Error;
use super::support::{Ctx, Lru, RateLimiter, SingleFlight};
use super::sync::{rand_intn, ClientTree, LinkCache};
use super::tree::{parse_entry, parse_link, parse_root, truncate_hash, Entry, LinkEntry, RootEntry, Tree, LINK_PREFIX};
use super::base32;
use crate::enode::{valid_schemes, Node, NodeIterator};
use crate::enr::IdentityScheme;
use crate::util::{BoxFuture, Signal};
use quorum_common::duration::Duration as QDuration;
use quorum_common::mclock::{self, AbsTime, Clock};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Go `Resolver`: a DNS resolver that can query TXT records.
pub trait Resolver: Send + Sync {
    fn lookup_txt<'a>(&'a self, domain: &'a str) -> BoxFuture<'a, Result<Vec<String>, String>>;
}

/// Go `Config`: holds configuration options for the client. Zero values select the defaults.
#[derive(Clone, Default)]
pub struct Config {
    /// timeout used for DNS lookups (default 5s)
    pub timeout: Duration,
    /// time between tree root update checks (default 30min)
    pub recheck_interval: Duration,
    /// maximum number of cached records (default 1000)
    pub cache_limit: usize,
    /// maximum DNS requests / second (default 3)
    pub rate_limit: f64,
    /// acceptable ENR identity schemes (default `enode::valid_schemes`)
    pub valid_schemes: Option<Arc<dyn IdentityScheme + Send + Sync>>,
    /// the DNS resolver to use (defaults to the system DNS)
    pub resolver: Option<Arc<dyn Resolver>>,
}

/// Go `enode.ValidSchemes` as a shareable `IdentityScheme`.
struct DefaultSchemes;

impl IdentityScheme for DefaultSchemes {
    fn verify(&self, r: &crate::enr::Record, sig: &[u8]) -> Result<(), crate::enr::Error> {
        IdentityScheme::verify(valid_schemes(), r, sig)
    }
    fn node_addr(&self, r: &crate::enr::Record) -> Option<Vec<u8>> {
        IdentityScheme::node_addr(valid_schemes(), r)
    }
}

pub(crate) struct ResolvedConfig {
    pub timeout: Duration,
    pub recheck_interval: Duration,
    pub cache_limit: usize,
    pub rate_limit: f64,
    pub valid_schemes: Arc<dyn IdentityScheme + Send + Sync>,
    pub resolver: Arc<dyn Resolver>,
}

impl Config {
    /// Go `withDefaults`.
    fn with_defaults(self) -> ResolvedConfig {
        const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);
        const DEFAULT_RECHECK: Duration = Duration::from_secs(30 * 60);
        const DEFAULT_RATE_LIMIT: f64 = 3.0;
        const DEFAULT_CACHE: usize = 1000;
        ResolvedConfig {
            timeout: if self.timeout.is_zero() { DEFAULT_TIMEOUT } else { self.timeout },
            recheck_interval: if self.recheck_interval.is_zero() { DEFAULT_RECHECK } else { self.recheck_interval },
            cache_limit: if self.cache_limit == 0 { DEFAULT_CACHE } else { self.cache_limit },
            rate_limit: if self.rate_limit == 0.0 { DEFAULT_RATE_LIMIT } else { self.rate_limit },
            valid_schemes: self.valid_schemes.unwrap_or_else(|| Arc::new(DefaultSchemes)),
            resolver: self.resolver.unwrap_or_else(|| Arc::new(super::dns::SystemResolver::new())),
        }
    }
}

/// Go `Client`: discovers nodes by querying DNS servers.
pub struct Client {
    pub(crate) cfg: ResolvedConfig,
    pub(crate) clock: Arc<dyn Clock>,
    entries: Mutex<Lru<Entry>>,
    ratelimit: RateLimiter,
    sf_root: SingleFlight<RootEntry>,
    sf_entry: SingleFlight<Entry>,
}

impl Client {
    /// Go `NewClient`.
    pub fn new(cfg: Config) -> Arc<Client> {
        Self::new_with_clock(cfg, Arc::new(mclock::System))
    }

    /// Like [`Client::new`] with an explicit clock (Go tests assign `c.clock`).
    pub(crate) fn new_with_clock(cfg: Config, clock: Arc<dyn Clock>) -> Arc<Client> {
        let cfg = cfg.with_defaults();
        let entries = Mutex::new(Lru::new(cfg.cache_limit));
        let ratelimit = RateLimiter::new(cfg.rate_limit, 10);
        Arc::new(Client { cfg, clock, entries, ratelimit, sf_root: SingleFlight::default(), sf_entry: SingleFlight::default() })
    }

    /// Go `SyncTree`: downloads the entire node tree at the given URL.
    pub async fn sync_tree(self: &Arc<Self>, url: &str) -> Result<Tree, Error> {
        let le = parse_link(url).map_err(|e| Error::Other(format!("invalid enrtree URL: {e}")))?;
        let ct = ClientTree::new(self.clone(), Arc::new(Mutex::new(LinkCache::default())), le);
        let mut t = Tree::empty();
        ct.sync_all(&mut t.entries).await?;
        t.root = ct.root();
        Ok(t)
    }

    /// Go `NewIterator`: creates an iterator that visits all nodes at the given tree URLs.
    /// It must be called from within a tokio runtime; `next` blocks the calling thread and so
    /// must not be called from an async task.
    pub fn new_iterator(self: &Arc<Self>, urls: &[&str]) -> Result<RandomIterator, Error> {
        let it = RandomIterator::new(self.clone());
        for url in urls {
            it.add_tree(url)?;
        }
        Ok(it)
    }

    /// Go `resolveRoot`: retrieves a root entry via DNS.
    pub(crate) async fn resolve_root(&self, ctx: &Ctx, loc: &LinkEntry) -> Result<RootEntry, Error> {
        self.sf_root
            .run(&loc.str, async {
                let res = ctx.run(self.cfg.resolver.lookup_txt(&loc.domain)).await?;
                crate::log::trace_v(
                    "Updating DNS discovery root",
                    &[("tree", loc.domain.clone().into()), ("err", (res.as_ref().err().cloned().unwrap_or_default()).into())],
                );
                let txts = res.map_err(Error::Other)?;
                for txt in &txts {
                    if txt.starts_with("enrtree-root:v1") {
                        return parse_and_verify_root(txt, loc);
                    }
                }
                Err(Error::name(&loc.domain, Error::NoRoot))
            })
            .await
    }

    /// Go `resolveEntry`: retrieves an entry from the cache or fetches it from the network
    /// if it isn't cached.
    pub(crate) async fn resolve_entry(&self, ctx: &Ctx, domain: &str, hash: &str) -> Result<Entry, Error> {
        // The rate limit always applies, even when the result might be cached. This is
        // important because it avoids hot-spinning in consumers of node iterators created on
        // this client.
        self.ratelimit.wait(ctx).await?;
        let cache_key = truncate_hash(hash);
        if let Some(e) = self.entries.lock().unwrap().get(&cache_key) {
            return Ok(e);
        }
        self.sf_entry
            .run(&cache_key, async {
                let e = self.do_resolve_entry(ctx, domain, hash).await?;
                self.entries.lock().unwrap().add(&cache_key, e.clone());
                Ok(e)
            })
            .await
    }

    /// Go `doResolveEntry`: fetches an entry via DNS.
    async fn do_resolve_entry(&self, ctx: &Ctx, domain: &str, hash: &str) -> Result<Entry, Error> {
        let want_hash = base32::decode(hash).map_err(|_| Error::Other("invalid base32 hash".into()))?;
        let name = format!("{hash}.{domain}");
        let res = ctx.run(self.cfg.resolver.lookup_txt(&name)).await?;
        crate::log::trace_v("DNS discovery lookup", &[("name", name.clone().into()), ("err", (res.as_ref().err().cloned().unwrap_or_default()).into())]);
        let txts = res.map_err(Error::Other)?;
        for txt in &txts {
            let parsed = parse_entry(txt, &*self.cfg.valid_schemes);
            if matches!(parsed, Err(Error::UnknownEntry)) {
                continue;
            }
            if !quorum_common::keccak256(txt.as_bytes()).0.starts_with(&want_hash) {
                return Err(Error::name(&name, Error::HashMismatch));
            }
            return parsed.map_err(|e| Error::name(&name, e));
        }
        Err(Error::name(&name, Error::NoEntry))
    }

    /// Waits on the injected clock for `d`; returns false if `ctx` was canceled first.
    pub(crate) async fn clock_wait(&self, ctx: &Ctx, d: QDuration) -> bool {
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let timer = self.clock.after_func(
            d,
            Box::new(move || {
                let _ = tx.send(());
            }),
        );
        let fired = tokio::select! {
            _ = rx => true,
            _ = ctx.cancel.wait() => false,
        };
        timer.stop();
        fired
    }
}

/// Go `parseAndVerifyRoot`.
fn parse_and_verify_root(txt: &str, loc: &LinkEntry) -> Result<RootEntry, Error> {
    let e = parse_root(txt)?;
    if !e.verify_signature(&loc.pubkey) {
        return Err(Error::entry("root", Error::InvalidSig));
    }
    Ok(e)
}

struct ItState {
    /// all trees
    trees: HashMap<String, Arc<ClientTree>>,
    closed: bool,
}

/// Go `randomIterator`: traverses a set of trees and returns nodes found in them.
pub struct RandomIterator {
    cur: Mutex<Option<Node>>,
    cancel: Signal,
    c: Arc<Client>,
    handle: tokio::runtime::Handle,
    lc: Arc<Mutex<LinkCache>>, // tracks tree dependencies
    mu: Mutex<ItState>,
}

impl RandomIterator {
    fn new(c: Arc<Client>) -> RandomIterator {
        RandomIterator {
            cur: Mutex::new(None),
            cancel: Signal::new(),
            c,
            handle: tokio::runtime::Handle::current(),
            lc: Arc::new(Mutex::new(LinkCache::default())),
            mu: Mutex::new(ItState { trees: HashMap::new(), closed: false }),
        }
    }

    /// The trees currently known to the iterator (Go tests read `it.trees`).
    #[cfg(test)]
    pub(crate) fn known_trees(&self) -> usize {
        self.mu.lock().unwrap().trees.len()
    }

    /// Go `addTree`: adds an enrtree:// URL to the iterator.
    fn add_tree(&self, url: &str) -> Result<(), Error> {
        let le = parse_link(url).map_err(|e| Error::Other(format!("invalid enrtree URL: {e}")))?;
        self.lc.lock().unwrap().add_link("", &le.str);
        Ok(())
    }

    /// Go `nextNode`: syncs random tree entries until it finds a node.
    async fn next_node(&self) -> Option<Node> {
        let ctx = Ctx::with_cancel(self.cancel.clone());
        loop {
            let ct = self.pick_tree(&ctx).await?;
            match ct.sync_random(&ctx).await {
                Err(err) => {
                    if err == Error::Canceled && self.cancel.is_fired() {
                        return None; // context canceled.
                    }
                    crate::log::debug_v("Error in DNS random node sync", &[("tree", ct.loc.domain.clone().into()), ("err", err.to_string().into())]);
                    continue;
                }
                Ok(Some(n)) => return Some(n),
                Ok(None) => {}
            }
        }
    }

    /// Go `pickTree`: returns a random tree to sync from.
    async fn pick_tree(&self, ctx: &Ctx) -> Option<Arc<ClientTree>> {
        loop {
            let wait_for = {
                let mut st = self.mu.lock().unwrap();
                if st.closed {
                    return None;
                }
                // Rebuild the trees map if any links have changed.
                let changed = self.lc.lock().unwrap().changed;
                if changed {
                    self.rebuild_trees(&mut st);
                    self.lc.lock().unwrap().changed = false;
                }

                let (can_sync, trees) = syncable_trees(&st);
                if can_sync {
                    // Pick a random tree.
                    return Some(trees[rand_intn(trees.len())].clone());
                } else if !trees.is_empty() {
                    // No sync action can be performed on any tree right now. The only
                    // meaningful thing to do is waiting for any root record to get updated.
                    trees
                } else {
                    // There are no trees left, the iterator was closed.
                    return None;
                }
            };
            if !self.wait_for_root_updates(ctx, &wait_for).await {
                // Iterator was closed while waiting.
                return None;
            }
        }
    }

    /// Go `waitForRootUpdates`: waits for the closest scheduled root check time on the given
    /// trees.
    async fn wait_for_root_updates(&self, ctx: &Ctx, trees: &[Arc<ClientTree>]) -> bool {
        let mut min_tree: Option<&Arc<ClientTree>> = None;
        let mut next_check = AbsTime(0);
        for ct in trees {
            let check = ct.next_scheduled_root_check();
            if min_tree.is_none() || check < next_check {
                min_tree = Some(ct);
                next_check = check;
            }
        }
        let min_tree = min_tree.unwrap();
        let sleep = next_check.sub(self.c.clock.now());
        crate::log::debug_v("DNS iterator waiting for root updates", &[("sleep", (format!("{sleep:?}")).into()), ("tree", min_tree.loc.domain.clone().into())]);
        self.c.clock_wait(ctx, sleep).await
    }

    /// Go `rebuildTrees`: rebuilds the 'trees' map.
    fn rebuild_trees(&self, st: &mut ItState) {
        let lc = self.lc.lock().unwrap();
        // Delete removed trees.
        st.trees.retain(|loc, _| lc.is_referenced(loc));
        // Add new trees.
        for loc in lc.backrefs.keys() {
            if !st.trees.contains_key(loc) {
                let link = parse_link(&format!("{LINK_PREFIX}{loc}")).expect("link in cache is valid");
                st.trees.insert(loc.clone(), Arc::new(ClientTree::new(self.c.clone(), self.lc.clone(), link)));
            }
        }
    }
}

/// Go `syncableTrees`: finds trees on which any meaningful sync action can be performed.
fn syncable_trees(st: &ItState) -> (bool, Vec<Arc<ClientTree>>) {
    let mut syncable = vec![];
    let mut disabled = vec![];
    for ct in st.trees.values() {
        if ct.can_sync_random() {
            syncable.push(ct.clone());
        } else {
            disabled.push(ct.clone());
        }
    }
    if !syncable.is_empty() {
        return (true, syncable);
    }
    (false, disabled)
}

impl NodeIterator for RandomIterator {
    /// Go `Next`: moves the iterator to the next node.
    fn next(&self) -> bool {
        let n = self.handle.block_on(self.next_node());
        let ok = n.is_some();
        *self.cur.lock().unwrap() = n;
        ok
    }

    /// Go `Node`: returns the current node.
    fn node(&self) -> Option<Node> {
        self.cur.lock().unwrap().clone()
    }

    /// Go `Close`: closes the iterator.
    fn close(&self) {
        self.cancel.fire();
        let mut st = self.mu.lock().unwrap();
        st.trees.clear();
        st.closed = true;
    }
}
