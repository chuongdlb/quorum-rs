//! Go `p2p/dnsdisc/sync.go`: the tree sync state machine.

use super::client::Client;
use super::error::Error;
use super::support::Ctx;
use super::tree::{Entry, LinkEntry, RootEntry};
use crate::enode::Node;
use quorum_common::mclock::AbsTime;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

/// This is the number of consecutive leaf requests that may fail before we consider
/// re-resolving the tree root.
const ROOT_RECHECK_FAIL_COUNT: i32 = 5;

/// Go `linkCache`: tracks links between trees.
#[derive(Default, Debug)]
pub(crate) struct LinkCache {
    pub backrefs: HashMap<String, HashSet<String>>,
    pub changed: bool,
}

impl LinkCache {
    pub fn is_referenced(&self, r: &str) -> bool {
        self.backrefs.get(r).map_or(false, |s| !s.is_empty())
    }

    pub fn add_link(&mut self, from: &str, to: &str) {
        if self.backrefs.get(to).map_or(false, |s| s.contains(from)) {
            return;
        }
        self.backrefs.entry(to.to_string()).or_default().insert(from.to_string());
        self.changed = true;
    }

    /// Go `resetLinks`: clears all links of the given tree.
    pub fn reset_links(&mut self, from: &str, keep: Option<&HashSet<String>>) {
        let mut stk = vec![from.to_string()];
        while let Some(item) = stk.pop() {
            let keys: Vec<String> = self.backrefs.keys().cloned().collect();
            for r in keys {
                if keep.map_or(false, |k| k.contains(&r)) {
                    continue;
                }
                let refs = self.backrefs.get_mut(&r).unwrap();
                if !refs.contains(&item) {
                    continue;
                }
                self.changed = true;
                refs.remove(&item);
                if refs.is_empty() {
                    self.backrefs.remove(&r);
                    stk.push(r);
                }
            }
        }
    }
}

/// Go `subtreeSync`: the sync of an ENR or link subtree.
pub(crate) struct SubtreeSync {
    pub root: String,
    pub missing: Vec<String>, // missing tree node hashes
    pub link: bool,           // true if this sync is for the link tree
    pub leaves: usize,        // counter of synced leaves
}

impl SubtreeSync {
    pub fn new(root: &str, link: bool) -> SubtreeSync {
        SubtreeSync { root: root.to_string(), missing: vec![root.to_string()], link, leaves: 0 }
    }

    pub fn done(&self) -> bool {
        self.missing.is_empty()
    }

    /// The bookkeeping half of Go `resolveNext`, applied to a resolved entry.
    pub fn accept(&mut self, e: &Entry) -> Result<(), Error> {
        match e {
            Entry::Enr(_) => {
                if self.link {
                    return Err(Error::EnrInLinkTree);
                }
                self.leaves += 1;
            }
            Entry::Link(_) => {
                if !self.link {
                    return Err(Error::LinkInEnrTree);
                }
                self.leaves += 1;
            }
            Entry::Branch(b) => self.missing.extend(b.children.iter().cloned()),
        }
        Ok(())
    }
}

pub(crate) struct CtState {
    pub last_root_check: AbsTime, // last revalidation of root
    pub leaf_fail_count: i32,
    pub root_fail_count: i32,
    pub root: Option<RootEntry>,
    pub enrs: Option<SubtreeSync>,
    pub links: Option<SubtreeSync>,
    pub cur_links: HashSet<String>, // links contained in this tree
    pub link_gc_root: String,       // root on which last link GC has run
}

/// Go `clientTree`: a full tree being synced.
pub(crate) struct ClientTree {
    pub c: Arc<Client>,
    pub loc: LinkEntry, // link to this tree
    pub lc: Arc<Mutex<LinkCache>>, // tracks all links between all trees
    pub st: Mutex<CtState>,
}

impl ClientTree {
    pub fn new(c: Arc<Client>, lc: Arc<Mutex<LinkCache>>, loc: LinkEntry) -> ClientTree {
        ClientTree {
            c,
            loc,
            lc,
            st: Mutex::new(CtState {
                last_root_check: AbsTime(0),
                leaf_fail_count: 0,
                root_fail_count: 0,
                root: None,
                enrs: None,
                links: None,
                cur_links: HashSet::new(),
                link_gc_root: String::new(),
            }),
        }
    }

    /// Go `syncAll`: retrieves all entries of the tree.
    pub async fn sync_all(&self, dest: &mut HashMap<String, Entry>) -> Result<(), Error> {
        self.update_root(&Ctx::background()).await?;
        self.resolve_all(true, dest).await?;
        self.resolve_all(false, dest).await?;
        Ok(())
    }

    pub fn root(&self) -> Option<RootEntry> {
        self.st.lock().unwrap().root.clone()
    }

    /// Go `syncRandom`: retrieves a single entry of the tree. The Node return value is Some
    /// if the entry was a node.
    pub async fn sync_random(&self, ctx: &Ctx) -> Result<Option<Node>, Error> {
        if self.root_update_due() {
            self.update_root(ctx).await?;
        }
        // Update fail counter for leaf request errors.
        let res = self.sync_random_inner(ctx).await;
        if res.is_err() {
            self.st.lock().unwrap().leaf_fail_count += 1;
        }
        res
    }

    async fn sync_random_inner(&self, ctx: &Ctx) -> Result<Option<Node>, Error> {
        // Link tree sync has priority, run it to completion before syncing ENRs.
        let links_done = self.st.lock().unwrap().links.as_ref().unwrap().done();
        if !links_done {
            self.sync_next_link(ctx).await?;
            return Ok(None);
        }
        self.gc_links();

        // Sync next random entry in ENR tree. Once every node has been visited, we simply
        // start over. This is fine because entries are cached internally by the client LRU
        // also by DNS resolvers.
        {
            let mut st = self.st.lock().unwrap();
            if st.enrs.as_ref().unwrap().done() {
                let eroot = st.root.as_ref().unwrap().eroot.clone();
                st.enrs = Some(SubtreeSync::new(&eroot, false));
            }
        }
        self.sync_next_random_enr(ctx).await
    }

    /// Go `canSyncRandom`: checks if any meaningful action can be performed by syncRandom.
    pub fn can_sync_random(&self) -> bool {
        // Note: the check for non-zero leaf count is very important here. If we're done
        // syncing all nodes, and no leaves were found, the tree is empty and we can't use it
        // for sync.
        if self.root_update_due() {
            return true;
        }
        let st = self.st.lock().unwrap();
        let links = st.links.as_ref().unwrap();
        let enrs = st.enrs.as_ref().unwrap();
        !links.done() || !enrs.done() || enrs.leaves != 0
    }

    /// Go `gcLinks`: removes outdated links from the global link cache. GC runs once when the
    /// link sync finishes.
    fn gc_links(&self) {
        let mut st = self.st.lock().unwrap();
        let done = st.links.as_ref().map_or(false, |l| l.done());
        let lroot = st.root.as_ref().unwrap().lroot.clone();
        if !done || lroot == st.link_gc_root {
            return;
        }
        self.lc.lock().unwrap().reset_links(&self.loc.str, Some(&st.cur_links));
        st.link_gc_root = lroot;
    }

    async fn sync_next_link(&self, ctx: &Ctx) -> Result<(), Error> {
        let hash = self.st.lock().unwrap().links.as_ref().unwrap().missing[0].clone();
        let e = self.resolve_next(ctx, &hash, true).await?;
        let mut st = self.st.lock().unwrap();
        st.links.as_mut().unwrap().missing.remove(0);
        if let Entry::Link(dest) = e {
            self.lc.lock().unwrap().add_link(&self.loc.str, &dest.str);
            st.cur_links.insert(dest.str.clone());
        }
        Ok(())
    }

    async fn sync_next_random_enr(&self, ctx: &Ctx) -> Result<Option<Node>, Error> {
        let (index, hash) = {
            let st = self.st.lock().unwrap();
            let missing = &st.enrs.as_ref().unwrap().missing;
            let index = rand_intn(missing.len());
            (index, missing[index].clone())
        };
        let e = self.resolve_next(ctx, &hash, false).await?;
        let mut st = self.st.lock().unwrap();
        remove_hash(&mut st.enrs.as_mut().unwrap().missing, index);
        match e {
            Entry::Enr(ee) => Ok(Some(ee.node)),
            _ => Ok(None),
        }
    }

    /// Go `subtreeSync.resolveNext`.
    async fn resolve_next(&self, ctx: &Ctx, hash: &str, links: bool) -> Result<Entry, Error> {
        let e = self.c.resolve_entry(ctx, &self.loc.domain, hash).await?;
        let mut st = self.st.lock().unwrap();
        let ts = if links { st.links.as_mut().unwrap() } else { st.enrs.as_mut().unwrap() };
        ts.accept(&e)?;
        Ok(e)
    }

    /// Go `subtreeSync.resolveAll`.
    async fn resolve_all(&self, links: bool, dest: &mut HashMap<String, Entry>) -> Result<(), Error> {
        loop {
            let hash = {
                let st = self.st.lock().unwrap();
                let ts = if links { st.links.as_ref().unwrap() } else { st.enrs.as_ref().unwrap() };
                if ts.done() {
                    return Ok(());
                }
                ts.missing[0].clone()
            };
            let ctx = Ctx::background().with_timeout(self.c.cfg.timeout);
            let e = self.resolve_next(&ctx, &hash, links).await?;
            dest.insert(hash, e);
            let mut st = self.st.lock().unwrap();
            let ts = if links { st.links.as_mut().unwrap() } else { st.enrs.as_mut().unwrap() };
            ts.missing.remove(0);
        }
    }

    /// Go `updateRoot`: ensures that the given tree has an up-to-date root.
    pub async fn update_root(&self, ctx: &Ctx) -> Result<(), Error> {
        if !self.slowdown_root_update(ctx).await {
            return Err(ctx.err().unwrap_or(Error::Canceled));
        }

        self.st.lock().unwrap().last_root_check = self.c.clock.now();
        let ctx = ctx.with_timeout(self.c.cfg.timeout);
        let root = match self.c.resolve_root(&ctx, &self.loc).await {
            Ok(r) => r,
            Err(e) => {
                self.st.lock().unwrap().root_fail_count += 1;
                return Err(e);
            }
        };
        let mut st = self.st.lock().unwrap();
        st.root_fail_count = 0;
        st.leaf_fail_count = 0;

        // Invalidate subtrees if changed.
        if st.links.as_ref().map_or(true, |l| root.lroot != l.root) {
            st.links = Some(SubtreeSync::new(&root.lroot, true));
            st.cur_links = HashSet::new();
        }
        if st.enrs.as_ref().map_or(true, |e| root.eroot != e.root) {
            st.enrs = Some(SubtreeSync::new(&root.eroot, false));
        }
        st.root = Some(root);
        Ok(())
    }

    /// Go `rootUpdateDue`: returns true when a root update is needed.
    pub fn root_update_due(&self) -> bool {
        let (no_root, too_many) = {
            let st = self.st.lock().unwrap();
            (st.root.is_none(), st.leaf_fail_count > ROOT_RECHECK_FAIL_COUNT)
        };
        let scheduled_check = self.c.clock.now() >= self.next_scheduled_root_check();
        no_root || too_many || scheduled_check
    }

    pub fn next_scheduled_root_check(&self) -> AbsTime {
        let last = self.st.lock().unwrap().last_root_check;
        last.add(self.c.cfg.recheck_interval.into())
    }

    /// Go `slowdownRootUpdate`: applies a delay to root resolution if is tried too
    /// frequently. This avoids busy polling when the client is offline. Returns true if the
    /// timeout passed, false if sync was canceled.
    async fn slowdown_root_update(&self, ctx: &Ctx) -> bool {
        use quorum_common::duration::Duration;
        let fails = self.st.lock().unwrap().root_fail_count;
        let delay = if fails > 20 {
            Duration::SECOND * 10
        } else if fails > 5 {
            Duration::SECOND * 5
        } else {
            return true;
        };
        self.c.clock_wait(ctx, delay).await
    }
}

impl std::fmt::Display for ClientTree {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.loc)
    }
}

/// Go `removeHash`: removes the element at index from h.
pub(crate) fn remove_hash(h: &mut Vec<String>, index: usize) {
    if h.len() == 1 {
        h.clear();
        return;
    }
    let last = h.len() - 1;
    if index < last {
        h[index] = std::mem::take(&mut h[last]);
    }
    h.truncate(last);
}

/// Go `rand.Intn(n)` (the global, randomly seeded source).
pub(crate) fn rand_intn(n: usize) -> usize {
    let mut b = [0u8; 8];
    getrandom::fill(&mut b).expect("getrandom");
    (u64::from_le_bytes(b) % n as u64) as usize
}
