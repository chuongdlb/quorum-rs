//! Port of `p2p/dnsdisc/client_test.go`.

use super::client::{Client, Config, RandomIterator, Resolver};
use super::error::Error;
use super::tree::{make_tree, sort_by_id, Tree};
use super::tree_tests::{parse_nodes, signing_key_for_testing, test_keys, test_nodes};
use crate::enode::{valid_schemes, Node, NodeIterator, ID};
use crate::util::BoxFuture;
use quorum_common::duration::Duration as QDuration;
use quorum_common::mclock::Simulated;
use quorum_crypto::PrivateKey;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap()
}

#[test]
fn client_sync_tree() {
    let nodes = [
        "enr:-HW4QOFzoVLaFJnNhbgMoDXPnOvcdVuj7pDpqRvh6BRDO68aVi5ZcjB3vzQRZH2IcLBGHzo8uUN3snqmgTiE56CH3AMBgmlkgnY0iXNlY3AyNTZrMaECC2_24YYkYHEgdzxlSNKQEnHhuNAbNlMlWJxrJxbAFvA",
        "enr:-HW4QAggRauloj2SDLtIHN1XBkvhFZ1vtf1raYQp9TBW2RD5EEawDzbtSmlXUfnaHcvwOizhVYLtr7e6vw7NAf6mTuoCgmlkgnY0iXNlY3AyNTZrMaECjrXI8TLNXU0f8cthpAMxEshUyQlK-AM0PW2wfrnacNI",
        "enr:-HW4QLAYqmrwllBEnzWWs7I5Ev2IAs7x_dZlbYdRdMUx5EyKHDXp7AV5CkuPGUPdvbv1_Ms1CPfhcGCvSElSosZmyoqAgmlkgnY0iXNlY3AyNTZrMaECriawHKWdDRk2xeZkrOXBQ0dfMFLHY4eENZwdufn1S1o",
    ];

    let r = MapResolver::new(
        &[
            ("n", "enrtree-root:v1 e=JWXYDBPXYWG6FX3GMDIBFA6CJ4 l=C7HRFPF3BLGF3YR4DY5KX3SMBE seq=1 sig=o908WmNp7LibOfPsr4btQwatZJ5URBr2ZAuxvK4UWHlsB9sUOTJQaGAlLPVAhM__XJesCHxLISo94z5Z2a463gA"),
            ("C7HRFPF3BLGF3YR4DY5KX3SMBE.n", "enrtree://AM5FCQLWIZX2QFPNJAP7VUERCCRNGRHWZG3YYHIUV7BVDQ5FDPRT2@morenodes.example.org"),
            ("JWXYDBPXYWG6FX3GMDIBFA6CJ4.n", "enrtree-branch:2XS2367YHAXJFGLZHVAWLQD4ZY,H4FHT4B454P6UXFD7JCYQ5PWDY,MHTDO6TMUBRIA2XWG5LUDACK24"),
            ("2XS2367YHAXJFGLZHVAWLQD4ZY.n", nodes[0]),
            ("H4FHT4B454P6UXFD7JCYQ5PWDY.n", nodes[1]),
            ("MHTDO6TMUBRIA2XWG5LUDACK24.n", nodes[2]),
        ],
    );
    let mut want_nodes = parse_nodes(&nodes);
    sort_by_id(&mut want_nodes);
    let want_links = vec!["enrtree://AM5FCQLWIZX2QFPNJAP7VUERCCRNGRHWZG3YYHIUV7BVDQ5FDPRT2@morenodes.example.org".to_string()];

    let rt = rt();
    let c = Client::new(Config { resolver: Some(Arc::new(r)), ..Default::default() });
    let stree = rt.block_on(c.sync_tree("enrtree://AKPYQIUQIL7PSIACI32J7FGZW56E5FKHEFCCOFHILBIMW3M6LWXS2@n")).expect("sync error");
    let mut got = stree.nodes();
    sort_by_id(&mut got);
    assert_eq!(got, want_nodes, "wrong nodes in synced tree");
    assert_eq!(stree.links(), want_links, "wrong links in synced tree");
    assert_eq!(stree.seq(), 1, "synced tree has wrong seq");
}

/// In this test, syncing the tree fails because it contains an invalid ENR entry.
#[test]
fn client_sync_tree_bad_node() {
    let r = MapResolver::new(
        &[
            ("n", "enrtree-root:v1 e=INDMVBZEEQ4ESVYAKGIYU74EAA l=C7HRFPF3BLGF3YR4DY5KX3SMBE seq=3 sig=Vl3AmunLur0JZ3sIyJPSH6A3Vvdp4F40jWQeCmkIhmcgwE4VC5U9wpK8C_uL_CMY29fd6FAhspRvq2z_VysTLAA"),
            ("C7HRFPF3BLGF3YR4DY5KX3SMBE.n", "enrtree://AM5FCQLWIZX2QFPNJAP7VUERCCRNGRHWZG3YYHIUV7BVDQ5FDPRT2@morenodes.example.org"),
            ("INDMVBZEEQ4ESVYAKGIYU74EAA.n", "enr:-----"),
        ],
    );
    let rt = rt();
    let c = Client::new(Config { resolver: Some(Arc::new(r)), ..Default::default() });
    let err = rt.block_on(c.sync_tree("enrtree://AKPYQIUQIL7PSIACI32J7FGZW56E5FKHEFCCOFHILBIMW3M6LWXS2@n")).err().expect("expected a sync error");
    let want = Error::name("INDMVBZEEQ4ESVYAKGIYU74EAA.n", Error::entry("enr", Error::InvalidEnr));
    assert_eq!(err, want, "expected sync error {want}, got {err}");
}

/// This test checks that randomIterator finds all entries.
#[test]
fn iterator() {
    let keys = test_keys(30);
    let nodes = test_nodes(&keys);
    let (tree, url) = make_test_tree("n", &nodes, &[]);
    let r = MapResolver::from_map(tree.to_txt("n"));

    let rt = rt();
    let _g = rt.enter();
    let c = Client::new(Config { resolver: Some(Arc::new(r)), rate_limit: 500.0, ..Default::default() });
    let it = c.new_iterator(&[&url]).unwrap();
    check_iterator(&it, &nodes);
}

/// This test checks if closing randomIterator races.
#[test]
fn iterator_close() {
    let keys = test_keys(500);
    let nodes = test_nodes(&keys);
    let (tree1, url1) = make_test_tree("t1", &nodes, &[]);

    let rt = rt();
    let _g = rt.enter();
    let c = Client::new(Config { resolver: Some(Arc::new(MapResolver::from_map(tree1.to_txt("t1")))), ..Default::default() });
    let it = Arc::new(c.new_iterator(&[&url1]).unwrap());

    let it2 = it.clone();
    let done = std::thread::spawn(move || {
        while it2.next() {
            let _ = it2.node();
        }
    });

    std::thread::sleep(Duration::from_millis(50));
    it.close();
    done.join().unwrap();
}

/// This test checks that randomIterator traverses linked trees as well as explicitly added
/// trees.
#[test]
fn iterator_links() {
    let keys = test_keys(40);
    let nodes = test_nodes(&keys);
    let (tree1, url1) = make_test_tree("t1", &nodes[..10], &[]);
    let (tree2, url2) = make_test_tree("t2", &nodes[10..], &[url1.clone()]);

    let rt = rt();
    let _g = rt.enter();
    let r = MapResolver::from_maps(&[tree1.to_txt("t1"), tree2.to_txt("t2")]);
    let c = Client::new(Config { resolver: Some(Arc::new(r)), rate_limit: 500.0, ..Default::default() });
    let it = c.new_iterator(&[&url2]).unwrap();

    check_iterator(&it, &nodes);
}

/// This test verifies that randomIterator re-checks the root of the tree to catch updates to
/// nodes.
#[test]
fn iterator_node_updates() {
    let clock = Simulated::new();
    let keys = test_keys(30);
    let mut nodes = test_nodes(&keys);
    let resolver = Arc::new(MapResolver::new(&[]));
    let rt = rt();
    let _g = rt.enter();
    let recheck = Duration::from_secs(20 * 60);
    let c = Client::new_with_clock(
        Config { resolver: Some(resolver.clone()), recheck_interval: recheck, rate_limit: 500.0, ..Default::default() },
        Arc::new(clock.clone()),
    );
    let (tree1, url) = make_test_tree("n", &nodes[..25], &[]);
    let it = c.new_iterator(&[&url]).unwrap();

    // Sync the original tree.
    resolver.add(tree1.to_txt("n"));
    check_iterator(&it, &nodes[..25]);

    // Ensure RandomNode returns the new nodes after the tree is updated.
    update_some_nodes(&keys, &mut nodes);
    let (tree2, _) = make_test_tree("n", &nodes, &[]);
    resolver.clear();
    resolver.add(tree2.to_txt("n"));

    clock.run(QDuration::from(recheck) + QDuration::SECOND);
    check_iterator(&it, &nodes);
}

/// This test checks that the tree root is rechecked when a couple of leaf requests have
/// failed. The test is just like iterator_node_updates, but without advancing the clock by
/// recheckInterval after the tree update.
#[test]
fn iterator_root_recheck_on_fail() {
    let clock = Simulated::new();
    let keys = test_keys(30);
    let mut nodes = test_nodes(&keys);
    let resolver = Arc::new(MapResolver::new(&[]));
    let rt = rt();
    let _g = rt.enter();
    let c = Client::new_with_clock(
        Config {
            resolver: Some(resolver.clone()),
            recheck_interval: Duration::from_secs(20 * 60),
            rate_limit: 500.0,
            // Disabling the cache is required for this test because the client doesn't
            // notice leaf failures if all records are cached.
            cache_limit: 1,
            ..Default::default()
        },
        Arc::new(clock.clone()),
    );
    let (tree1, url) = make_test_tree("n", &nodes[..25], &[]);
    let it = c.new_iterator(&[&url]).unwrap();

    // Sync the original tree.
    resolver.add(tree1.to_txt("n"));
    check_iterator(&it, &nodes[..25]);

    // Ensure RandomNode returns the new nodes after the tree is updated.
    update_some_nodes(&keys, &mut nodes);
    let (tree2, _) = make_test_tree("n", &nodes, &[]);
    resolver.clear();
    resolver.add(tree2.to_txt("n"));

    check_iterator(&it, &nodes);
}

/// This test checks that the iterator works correctly when the tree is initially empty.
#[test]
fn iterator_empty_tree() {
    let clock = Simulated::new();
    let keys = test_keys(1);
    let nodes = test_nodes(&keys);
    let resolver = Arc::new(MapResolver::new(&[]));
    let rt = rt();
    let _g = rt.enter();
    let recheck = Duration::from_secs(20 * 60);
    let c = Client::new_with_clock(
        Config { resolver: Some(resolver.clone()), recheck_interval: recheck, rate_limit: 500.0, ..Default::default() },
        Arc::new(clock.clone()),
    );
    let (tree1, url) = make_test_tree("n", &[], &[]);
    let (tree2, _) = make_test_tree("n", &nodes, &[]);
    resolver.add(tree1.to_txt("n"));

    // Start the iterator.
    let (tx, rx) = std::sync::mpsc::channel();
    let it = Arc::new(c.new_iterator(&[&url]).unwrap());
    let it2 = it.clone();
    std::thread::spawn(move || {
        it2.next();
        let _ = tx.send(it2.node());
    });

    // Wait for the client to get stuck in waitForRootUpdates.
    clock.wait_for_timers(1);

    // Now update the root.
    resolver.add(tree2.to_txt("n"));

    // Wait for it to pick up the root change.
    clock.run(QDuration::from(recheck));
    match rx.recv_timeout(Duration::from_secs(5)) {
        Ok(n) => assert_eq!(n.expect("iterator returned no node").id(), nodes[0].id(), "wrong node returned"),
        Err(_) => panic!("it.next() did not unblock within 5s of real time"),
    }
}

/// updateSomeNodes applies ENR updates to some of the given nodes.
fn update_some_nodes(keys: &[PrivateKey], nodes: &mut [Node]) {
    for i in 0..nodes.len() / 2 {
        let mut r = nodes[i].record();
        r.set(&crate::enr::Ip(std::net::IpAddr::from([127, 0, 0, 1])));
        r.set_seq(55);
        crate::enode::sign_v4(&mut r, &keys[i]).unwrap();
        nodes[i] = Node::new(valid_schemes(), &r).unwrap();
    }
}

/// This test verifies that randomIterator re-checks the root of the tree to catch updates to
/// links.
#[test]
fn iterator_link_updates() {
    let clock = Simulated::new();
    let keys = test_keys(30);
    let nodes = test_nodes(&keys);
    let resolver = Arc::new(MapResolver::new(&[]));
    let rt = rt();
    let _g = rt.enter();
    let recheck = Duration::from_secs(20 * 60);
    let c = Client::new_with_clock(
        Config { resolver: Some(resolver.clone()), recheck_interval: recheck, rate_limit: 500.0, ..Default::default() },
        Arc::new(clock.clone()),
    );
    let (tree3, url3) = make_test_tree("t3", &nodes[20..30], &[]);
    let (tree2, url2) = make_test_tree("t2", &nodes[10..20], &[]);
    let (tree1, url1) = make_test_tree("t1", &nodes[0..10], &[url2.clone()]);
    resolver.add(tree1.to_txt("t1"));
    resolver.add(tree2.to_txt("t2"));
    resolver.add(tree3.to_txt("t3"));

    let it = c.new_iterator(&[&url1]).unwrap();

    // Sync tree1 using RandomNode.
    check_iterator(&it, &nodes[..20]);

    // Add link to tree3, remove link to tree2.
    let (tree1, _) = make_test_tree("t1", &nodes[..10], &[url3.clone()]);
    resolver.add(tree1.to_txt("t1"));

    clock.run(QDuration::from(recheck) + QDuration::SECOND);

    let mut want_nodes = vec![];
    want_nodes.extend(tree1.nodes());
    want_nodes.extend(tree3.nodes());
    check_iterator(&it, &want_nodes);

    // Check that linked trees are GCed when they're no longer referenced.
    assert_eq!(it.known_trees(), 2, "client knows {} trees, want 2", it.known_trees());
}

fn check_iterator(it: &RandomIterator, want_nodes: &[Node]) {
    let mut want: HashMap<ID, Node> = want_nodes.iter().map(|n| (n.id(), n.clone())).collect();
    let max_calls = want_nodes.len() * 3;
    let mut calls = 0;
    while !want.is_empty() && calls < max_calls {
        assert!(it.next(), "Next returned false (call {calls})");
        let n = it.node().unwrap();
        want.remove(&n.id());
        calls += 1;
    }
    let missing: HashSet<_> = want.keys().collect();
    assert!(missing.is_empty(), "iterator didn't discover nodes {missing:?}");
}

fn make_test_tree(domain: &str, nodes: &[Node], links: &[String]) -> (Tree, String) {
    let mut tree = make_tree(1, nodes, links).unwrap();
    let url = tree.sign(&signing_key_for_testing(), domain).unwrap();
    (tree, url)
}

/// Go `mapResolver`.
pub(crate) struct MapResolver {
    m: Mutex<HashMap<String, String>>,
}

impl MapResolver {
    pub fn new(records: &[(&str, &str)]) -> MapResolver {
        MapResolver { m: Mutex::new(records.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()) }
    }

    pub fn from_map(m: HashMap<String, String>) -> MapResolver {
        MapResolver { m: Mutex::new(m) }
    }

    pub fn from_maps(maps: &[HashMap<String, String>]) -> MapResolver {
        let r = MapResolver::new(&[]);
        for m in maps {
            r.add(m.clone());
        }
        r
    }

    pub fn clear(&self) {
        self.m.lock().unwrap().clear();
    }

    pub fn add(&self, m: HashMap<String, String>) {
        self.m.lock().unwrap().extend(m);
    }
}

impl Resolver for MapResolver {
    fn lookup_txt<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Vec<String>, String>> {
        Box::pin(async move {
            match self.m.lock().unwrap().get(name) {
                Some(record) => Ok(vec![record.clone()]),
                None => Err("not found".into()),
            }
        })
    }
}
