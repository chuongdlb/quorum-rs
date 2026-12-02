//! Port of `p2p/discover/table_test.go` and `table_util_test.go`.

use super::node::DNode;
use super::table::*;
use super::DiscError;
use crate::enode::{dist_cmp, log_dist, sign_null, Node, DB, ID};
use crate::enr::{self, Record};
use crate::netutil::DistinctNetSet;
use crate::util::BoxFuture;
use quorum_crypto::{hex_to_ecdsa, PrivateKey};
use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::{Arc, Mutex};

/// A tiny xorshift generator for the property tests (Go uses `testing/quick` with
/// `math/rand` seeded from the clock).
pub(crate) struct TestRng(u64);

impl TestRng {
    pub fn new() -> TestRng {
        let mut b = [0u8; 8];
        getrandom::fill(&mut b).unwrap();
        TestRng(u64::from_le_bytes(b) | 1)
    }
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub fn intn(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    pub fn id(&mut self) -> ID {
        let mut id = ID::default();
        for c in id.0.chunks_mut(8) {
            c.copy_from_slice(&self.next().to_le_bytes());
        }
        id
    }
    pub fn ip4(&mut self) -> IpAddr {
        let b = self.next().to_le_bytes();
        IpAddr::from([b[0], b[1], b[2], b[3]])
    }
}

pub(crate) fn null_node() -> Node {
    let mut r = Record::default();
    r.set(&enr::Ip(IpAddr::from([0, 0, 0, 0])));
    sign_null(&mut r, ID::default())
}

/// Go `newTestTable`.
pub(crate) fn new_test_table(t: Arc<dyn TableTransport>) -> (Table, Arc<DB>) {
    let db = Arc::new(DB::new_memory());
    let tab = Table::new(t, db.clone(), &[]).unwrap();
    tab.start();
    (tab, db)
}

/// Go `nodeAtDistance`: a node for which `LogDist(base, n.id) == ld`.
pub(crate) fn node_at_distance(base: &ID, ld: i32, ip: IpAddr) -> DNode {
    let mut r = Record::default();
    r.set(&enr::Ip(ip));
    DNode::wrap(&sign_null(&mut r, id_at_distance(base, ld)))
}

/// Go `nodesAtDistance`.
pub(crate) fn nodes_at_distance(base: &ID, ld: i32, n: usize) -> Vec<Node> {
    (0..n).map(|i| node_at_distance(base, ld, int_ip(i as i32)).node).collect()
}

/// Go `idAtDistance`: returns an ID such that `LogDist(a, b) == n`.
pub(crate) fn id_at_distance(a: &ID, n: i32) -> ID {
    if n == 0 {
        return *a;
    }
    let mut rng = TestRng::new();
    // flip bit at position n, fill the rest with random bits
    let mut b = *a;
    let mut pos = a.0.len() as i32 - n / 8 - 1;
    let mut bit = 0x01u8 << ((n % 8) as u8).wrapping_sub(1) as u32 % 8;
    if n % 8 == 0 {
        // Go: byte(n%8)-1 wraps to 255 and the shift yields 0.
        bit = 0;
    }
    if bit == 0 {
        pos += 1;
        bit = 0x80;
    }
    let p = pos as usize;
    b.0[p] = a.0[p] & !bit | !a.0[p] & bit;
    for i in p + 1..a.0.len() {
        b.0[i] = rng.intn(255) as u8;
    }
    b
}

pub(crate) fn int_ip(i: i32) -> IpAddr {
    IpAddr::from([i as u8, 0, 2, i as u8])
}

/// Go `fillBucket`: inserts nodes into the given bucket until it is full.
pub(crate) fn fill_bucket(tab: &Table, n: &DNode) -> DNode {
    let self_id = tab.self_node().id();
    let ld = log_dist(&self_id, &n.id());
    let bi = tab.bucket_index(&n.id());
    let mut st = tab.state();
    while st.buckets[bi].entries.len() < BUCKET_SIZE {
        st.buckets[bi].entries.push(node_at_distance(&self_id, ld, int_ip(ld)));
    }
    st.buckets[bi].entries[BUCKET_SIZE - 1].clone()
}

/// Go `fillTable`.
pub(crate) fn fill_table(tab: &Table, nodes: &[DNode]) {
    for n in nodes {
        tab.add_seen_node(n.clone());
    }
}

/// Go `pingRecorder`.
pub(crate) struct PingRecorder {
    pub st: Mutex<PingState>,
    n: Node,
}

#[derive(Default)]
pub(crate) struct PingState {
    pub dead: HashMap<ID, bool>,
    pub pinged: HashMap<ID, bool>,
    pub records: HashMap<ID, Node>,
}

impl PingRecorder {
    pub fn new() -> Arc<PingRecorder> {
        Arc::new(PingRecorder { st: Mutex::new(PingState::default()), n: null_node() })
    }

    /// Go `updateRecord`: future calls to ping and requestENR will return this record.
    pub fn update_record(&self, n: Node) {
        self.st.lock().unwrap().records.insert(n.id(), n);
    }
}

impl TableTransport for PingRecorder {
    fn self_node(&self) -> Node {
        self.n.clone()
    }

    fn request_enr<'a>(&'a self, n: &'a Node) -> BoxFuture<'a, Result<Node, DiscError>> {
        Box::pin(async move {
            let st = self.st.lock().unwrap();
            if st.dead.get(&n.id()).copied().unwrap_or(false) || !st.records.contains_key(&n.id()) {
                return Err(DiscError::Timeout);
            }
            Ok(st.records[&n.id()].clone())
        })
    }

    fn lookup_random(&self) -> BoxFuture<'_, Vec<Node>> {
        Box::pin(async { vec![] })
    }

    fn lookup_self(&self) -> BoxFuture<'_, Vec<Node>> {
        Box::pin(async { vec![] })
    }

    fn ping<'a>(&'a self, n: &'a Node) -> BoxFuture<'a, Result<u64, DiscError>> {
        Box::pin(async move {
            let mut st = self.st.lock().unwrap();
            st.pinged.insert(n.id(), true);
            if st.dead.get(&n.id()).copied().unwrap_or(false) {
                return Err(DiscError::Timeout);
            }
            Ok(st.records.get(&n.id()).map(|r| r.seq()).unwrap_or(0))
        })
    }
}

pub(crate) fn has_duplicates(slice: &[DNode]) -> bool {
    let mut seen = HashSet::new();
    for e in slice {
        if !seen.insert(e.id()) {
            return true;
        }
    }
    false
}

pub(crate) fn sorted_by_distance_to(distbase: &ID, slice: &[DNode]) -> bool {
    slice.windows(2).all(|w| dist_cmp(distbase, &w[0].id(), &w[1].id()) <= 0)
}

pub(crate) fn hex_enc_privkey(h: &str) -> PrivateKey {
    hex_to_ecdsa(h).unwrap()
}

fn tab_bucket_entries(tab: &Table, id: &ID) -> Vec<DNode> {
    let bi = tab.bucket_index(id);
    tab.state().buckets[bi].entries.clone()
}

fn same_nodes(a: &[DNode], b: &[DNode]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.id() == y.id() && x.ip() == y.ip() && x.seq() == y.seq())
}

// ---- tests ----------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn table_ping_replace() {
    for (new_responding, last_responding) in [(true, true), (false, true), (true, false), (false, false)] {
        test_ping_replace(new_responding, last_responding).await;
    }
}

async fn test_ping_replace(new_node_is_responding: bool, last_in_bucket_is_responding: bool) {
    let transport = PingRecorder::new();
    let (tab, _db) = new_test_table(transport.clone());
    tab.inner.init_done.wait().await;

    // Fill up the sender's bucket.
    let ping_key = hex_enc_privkey("45a915e4d060149eb4365960e6a7a45f334393093061116b197e3240065ff2d8");
    let ping_sender = DNode::wrap(&crate::enode::new_v4(&ping_key.public_key(), Some(IpAddr::from([127, 0, 0, 1])), 99, 99));
    let last = fill_bucket(&tab, &ping_sender);

    // Add the sender as if it just pinged us. Revalidate should replace the last node in its
    // bucket if it is unresponsive. Revalidate again to ensure that
    {
        let mut st = transport.st.lock().unwrap();
        st.dead.insert(last.id(), !last_in_bucket_is_responding);
        st.dead.insert(ping_sender.id(), !new_node_is_responding);
    }
    tab.add_seen_node(ping_sender.clone());
    tab.do_revalidate().await;
    tab.do_revalidate().await;

    assert!(transport.st.lock().unwrap().pinged.get(&last.id()).copied().unwrap_or(false), "table did not ping last node in bucket");

    let entries = tab_bucket_entries(&tab, &ping_sender.id());
    let mut want_size = BUCKET_SIZE;
    if !last_in_bucket_is_responding && !new_node_is_responding {
        want_size -= 1;
    }
    assert_eq!(entries.len(), want_size, "wrong bucket size after bond (new={new_node_is_responding}, last={last_in_bucket_is_responding})");
    assert_eq!(contains(&entries, &last.id()), last_in_bucket_is_responding, "last entry found");
    let want_new_entry = new_node_is_responding && !last_in_bucket_is_responding;
    assert_eq!(contains(&entries, &ping_sender.id()), want_new_entry, "new entry found");
    tab.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn bucket_bump_no_duplicates() {
    let mut rng = TestRng::new();
    for _ in 0..1000 {
        // generate a random list of nodes. this will be the content of the bucket.
        let n = rng.intn(BUCKET_SIZE - 1) + 1;
        let zero = ID::default();
        let nodes: Vec<DNode> = (0..n).map(|_| node_at_distance(&zero, 200, int_ip(200))).collect();
        // generate random bump positions.
        let bumps: Vec<usize> = (0..rng.intn(100)).map(|_| rng.intn(nodes.len())).collect();

        let (tab, _db) = new_test_table(PingRecorder::new());
        {
            let mut st = tab.state();
            let bi = 0;
            st.buckets[bi].entries = nodes.clone();
            for (i, pos) in bumps.iter().enumerate() {
                let target = st.buckets[bi].entries[*pos].clone();
                tab.bump_in_bucket(&mut st, bi, &target);
                assert!(!has_duplicates(&st.buckets[bi].entries), "bucket has duplicates after {}/{} bumps", i + 1, bumps.len());
            }
        }
        tab.close().await;
    }
}

/// Go `checkIPLimitInvariant`: checks that ip limit sets contain an entry for every node in
/// the table and no extra entries.
fn check_ip_limit_invariant(tab: &Table) {
    let mut tabset = DistinctNetSet::new(TABLE_SUBNET, TABLE_IP_LIMIT);
    let st = tab.state();
    for b in &st.buckets {
        for n in &b.entries {
            if let Some(ip) = n.ip() {
                tabset.add(&ip);
            }
        }
    }
    assert_eq!(tabset.to_string(), st.ips.to_string(), "table IP set is incorrect");
}

// This checks that the table-wide IP limit is applied correctly.
#[tokio::test(flavor = "multi_thread")]
async fn table_ip_limit() {
    let (tab, _db) = new_test_table(PingRecorder::new());
    for i in 0..TABLE_IP_LIMIT as i32 + 1 {
        let n = node_at_distance(&tab.self_node().id(), i, IpAddr::from([172, 0, 1, i as u8]));
        tab.add_seen_node(n);
    }
    assert!(tab.len() <= TABLE_IP_LIMIT as usize, "too many nodes in table");
    check_ip_limit_invariant(&tab);
    tab.close().await;
}

// This checks that the per-bucket IP limit is applied correctly.
#[tokio::test(flavor = "multi_thread")]
async fn table_bucket_ip_limit() {
    let (tab, _db) = new_test_table(PingRecorder::new());
    let d = 3;
    for i in 0..BUCKET_IP_LIMIT as i32 + 1 {
        let n = node_at_distance(&tab.self_node().id(), d, IpAddr::from([172, 0, 1, i as u8]));
        tab.add_seen_node(n);
    }
    assert!(tab.len() <= BUCKET_IP_LIMIT as usize, "too many nodes in table");
    check_ip_limit_invariant(&tab);
    tab.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn table_findnode_by_id() {
    let mut rng = TestRng::new();
    for _ in 0..1000 {
        // for any node table, Target and N
        let target = rng.id();
        let n = rng.intn(BUCKET_SIZE);
        let all: Vec<DNode> = (0..rng.intn(50))
            .map(|_| {
                let mut r = Record::default();
                r.set(&enr::Ip(rng.ip4()));
                let mut dn = DNode::wrap(&sign_null(&mut r, rng.id()));
                dn.liveness_checks = 1;
                dn
            })
            .collect();
        let (tab, _db) = new_test_table(PingRecorder::new());
        fill_table(&tab, &all);

        // check that closest(Target, N) returns nodes
        let result = tab.findnode_by_id(target, n, false).entries;
        assert!(!has_duplicates(&result), "result contains duplicates");
        assert!(sorted_by_distance_to(&target, &result), "result is not sorted by distance to target");

        // check that the number of results is min(N, tablen)
        let want_n = n.min(tab.len());
        assert_eq!(result.len(), want_n, "wrong number of nodes");
        if !result.is_empty() {
            // check that the result nodes have minimum distance to target.
            let farthest = result[result.len() - 1].id();
            let st = tab.state();
            for b in &st.buckets {
                for e in &b.entries {
                    if contains(&result, &e.id()) {
                        continue; // don't run the check below for nodes in result
                    }
                    assert!(dist_cmp(&target, &e.id(), &farthest) >= 0, "table contains node that is closer to target but it's not in result");
                }
            }
        }
        drop(tab.state());
        tab.close().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn table_read_random_nodes_get_all() {
    let mut rng = TestRng::new();
    for _ in 0..200 {
        let mut buf: Vec<Option<Node>> = vec![None; rng.intn(1000)];
        let (tab, _db) = new_test_table(PingRecorder::new());
        tab.inner.init_done.wait().await;
        for _ in 0..buf.len() {
            let nb = tab.state().buckets.len();
            let ld = rng.intn(nb) as i32;
            fill_table(&tab, &[node_at_distance(&tab.self_node().id(), ld, int_ip(ld))]);
        }
        let got_n = tab.read_random_nodes(&mut buf);
        assert_eq!(got_n, tab.len(), "wrong number of nodes");
        let wrapped: Vec<DNode> = buf[..got_n].iter().map(|n| DNode::wrap(n.as_ref().unwrap())).collect();
        assert!(!has_duplicates(&wrapped), "result contains duplicates");
        tab.close().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn table_add_verified_node() {
    let (tab, _db) = new_test_table(PingRecorder::new());
    tab.inner.init_done.wait().await;

    // Insert two nodes.
    let self_id = tab.self_node().id();
    let n1 = node_at_distance(&self_id, 256, IpAddr::from([88, 77, 66, 1]));
    let n2 = node_at_distance(&self_id, 256, IpAddr::from([88, 77, 66, 2]));
    tab.add_seen_node(n1.clone());
    tab.add_seen_node(n2.clone());

    // Verify bucket content:
    let bcontent = vec![n1.clone(), n2.clone()];
    assert!(same_nodes(&tab_bucket_entries(&tab, &n1.id()), &bcontent), "wrong bucket content");

    // Add a changed version of n2.
    let mut newrec = n2.node.record();
    newrec.set(&enr::Ip(IpAddr::from([99, 99, 99, 99])));
    let newn2 = DNode::wrap(&sign_null(&mut newrec, n2.id()));
    tab.add_verified_node(newn2.clone());

    // Check that bucket is updated correctly.
    let new_bcontent = vec![newn2, n1.clone()];
    assert!(same_nodes(&tab_bucket_entries(&tab, &n1.id()), &new_bcontent), "wrong bucket content after update");
    check_ip_limit_invariant(&tab);
    tab.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn table_add_seen_node() {
    let (tab, _db) = new_test_table(PingRecorder::new());
    tab.inner.init_done.wait().await;

    // Insert two nodes.
    let self_id = tab.self_node().id();
    let n1 = node_at_distance(&self_id, 256, IpAddr::from([88, 77, 66, 1]));
    let n2 = node_at_distance(&self_id, 256, IpAddr::from([88, 77, 66, 2]));
    tab.add_seen_node(n1.clone());
    tab.add_seen_node(n2.clone());

    // Verify bucket content:
    let bcontent = vec![n1.clone(), n2.clone()];
    assert!(same_nodes(&tab_bucket_entries(&tab, &n1.id()), &bcontent), "wrong bucket content");

    // Add a changed version of n2.
    let mut newrec = n2.node.record();
    newrec.set(&enr::Ip(IpAddr::from([99, 99, 99, 99])));
    let newn2 = DNode::wrap(&sign_null(&mut newrec, n2.id()));
    tab.add_seen_node(newn2);

    // Check that bucket content is unchanged.
    assert!(same_nodes(&tab_bucket_entries(&tab, &n1.id()), &bcontent), "wrong bucket content after update");
    check_ip_limit_invariant(&tab);
    tab.close().await;
}

// This test checks that ENR updates happen during revalidation. If a node in the table
// announces a new sequence number, the new record should be pulled.
#[tokio::test(flavor = "multi_thread")]
async fn table_revalidate_sync_record() {
    let transport = PingRecorder::new();
    let (tab, _db) = new_test_table(transport.clone());
    tab.inner.init_done.wait().await;

    // Insert a node.
    let mut r = Record::default();
    r.set(&enr::Ip(IpAddr::from([127, 0, 0, 1])));
    let mut id = ID::default();
    id.0[0] = 1;
    let n1 = DNode::wrap(&sign_null(&mut r, id));
    tab.add_seen_node(n1);

    // Update the node record.
    r.set(&enr::WithEntry::new("foo", "bar".to_string()));
    let n2 = sign_null(&mut r, id);
    transport.update_record(n2.clone());

    tab.do_revalidate().await;
    let intable = tab.get_node(&id).expect("node in table");
    assert_eq!(intable.to_string(), n2.to_string(), "table contains old record with seq {}, want seq {}", intable.seq(), n2.seq());
    tab.close().await;
}
