//! Port of `p2p/discover/v4_lookup_test.go`.

use super::node::{DNode, UdpAddr};
use super::table::BUCKET_SIZE;
use super::table_tests::{fill_table, has_duplicates, hex_enc_privkey, sorted_by_distance_to};
use super::v4_udp::{node_to_rpc, UdpV4};
use super::v4_udp_tests::{future_exp, DgramPipe, UdpTest};
use super::v4wire::{self, Packet, Pubkey};
use crate::enode::{dist_cmp, log_dist, sign_v4, valid_schemes, Node, ID};
use crate::enr::{self, Record};
use quorum_crypto::PrivateKey;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

const TARGET: &str = "5d485bdcbe9bc89314a10ae9231e429d33853e3a8fa2af39f5f827370a2e4185e344ace5d16237491dad41f278f1d3785210d29ace76cd627b9147ee340b1125";

const DISTS: &[(usize, &[&str])] = &[
        (251, &[
            "29738ba0c1a4397d6a65f292eee07f02df8e58d41594ba2be3cf84ce0fc58169",
            "511b1686e4e58a917f7f848e9bf5539d206a68f5ad6b54b552c2399fe7d174ae",
            "d09e5eaeec0fd596236faed210e55ef45112409a5aa7f3276d26646080dcfaeb",
            "c1e20dbbf0d530e50573bd0a260b32ec15eb9190032b4633d44834afc8afe578",
            "ed5f38f5702d92d306143e5d9154fb21819777da39af325ea359f453d179e80b",
        ]),
        (252, &[
            "1c9b1cafbec00848d2c174b858219914b42a7d5c9359b1ca03fd650e8239ae94",
            "e0e1e8db4a6f13c1ffdd3e96b72fa7012293ced187c9dcdcb9ba2af37a46fa10",
            "3d53823e0a0295cb09f3e11d16c1b44d07dd37cec6f739b8df3a590189fe9fb9",
        ]),
        (253, &[
            "2d0511ae9bf590166597eeab86b6f27b1ab761761eaea8965487b162f8703847",
            "6cfbd7b8503073fc3dbdb746a7c672571648d3bd15197ccf7f7fef3d904f53a2",
            "a30599b12827b69120633f15b98a7f6bc9fc2e9a0fd6ae2ebb767c0e64d743ab",
            "14a98db9b46a831d67eff29f3b85b1b485bb12ae9796aea98d91be3dc78d8a91",
            "2369ff1fc1ff8ca7d20b17e2673adc3365c3674377f21c5d9dafaff21fe12e24",
            "9ae91101d6b5048607f41ec0f690ef5d09507928aded2410aabd9237aa2727d7",
            "05e3c59090a3fd1ae697c09c574a36fcf9bedd0afa8fe3946f21117319ca4973",
            "06f31c5ea632658f718a91a1b1b9ae4b7549d7b3bc61cbc2be5f4a439039f3ad",
        ]),
        (254, &[
            "dec742079ec00ff4ec1284d7905bc3de2366f67a0769431fd16f80fd68c58a7c",
            "ff02c8861fa12fbd129d2a95ea663492ef9c1e51de19dcfbbfe1c59894a28d2b",
            "4dded9e4eefcbce4262be4fd9e8a773670ab0b5f448f286ec97dfc8cf681444a",
            "750d931e2a8baa2c9268cb46b7cd851f4198018bed22f4dceb09dd334a2395f6",
            "ce1435a956a98ffec484cd11489c4f165cf1606819ab6b521cee440f0c677e9e",
            "996e7f8d1638be92d7328b4770f47e5420fc4bafecb4324fd33b1f5d9f403a75",
            "ebdc44e77a6cc0eb622e58cf3bb903c3da4c91ca75b447b0168505d8fc308b9c",
            "46bd1eddcf6431bea66fc19ebc45df191c1c7d6ed552dcdc7392885009c322f0",
        ]),
        (255, &[
            "da8645f90826e57228d9ea72aff84500060ad111a5d62e4af831ed8e4b5acfb8",
            "3c944c5d9af51d4c1d43f5d0f3a1a7ef65d5e82744d669b58b5fed242941a566",
            "5ebcde76f1d579eebf6e43b0ffe9157e65ffaa391175d5b9aa988f47df3e33da",
            "97f78253a7d1d796e4eaabce721febcc4550dd68fb11cc818378ba807a2cb7de",
            "a38cd7dc9b4079d1c0406afd0fdb1165c285f2c44f946eca96fc67772c988c7d",
            "d64cbb3ffdf712c372b7a22a176308ef8f91861398d5dbaf326fd89c6eaeef1c",
            "d269609743ef29d6446e3355ec647e38d919c82a4eb5837e442efd7f4218944f",
            "d8f7bcc4a530efde1d143717007179e0d9ace405ddaaf151c4d863753b7fd64c",
        ]),
        (256, &[
            "8c5b422155d33ea8e9d46f71d1ad3e7b24cb40051413ffa1a81cff613d243ba9",
            "937b1af801def4e8f5a3a8bd225a8bcff1db764e41d3e177f2e9376e8dd87233",
            "120260dce739b6f71f171da6f65bc361b5fad51db74cf02d3e973347819a6518",
            "1fa56cf25d4b46c2bf94e82355aa631717b63190785ac6bae545a88aadc304a9",
            "3c38c503c0376f9b4adcbe935d5f4b890391741c764f61b03cd4d0d42deae002",
            "3a54af3e9fa162bc8623cdf3e5d9b70bf30ade1d54cc3abea8659aba6cff471f",
            "6799a02ea1999aefdcbcc4d3ff9544478be7365a328d0d0f37c26bd95ade0cda",
            "e24a7bc9051058f918646b0f6e3d16884b2a55a15553b89bab910d55ebc36116",
        ]),
];

/// Go `preminedTestnet`.
pub(crate) struct PreminedTestnet {
    pub target: Pubkey,
    pub dists: Vec<Vec<PrivateKey>>, // indexed by distance, 0..=256
}

impl PreminedTestnet {
    /// Go `lookupTestnet`.
    pub fn lookup_testnet() -> PreminedTestnet {
        let tb = hex::decode(TARGET).unwrap();
        let mut target = Pubkey([0; 64]);
        target.0.copy_from_slice(&tb);
        let mut dists: Vec<Vec<PrivateKey>> = vec![vec![]; 257];
        for (d, keys) in DISTS {
            dists[*d] = keys.iter().map(|k| hex_enc_privkey(k)).collect();
        }
        PreminedTestnet { target, dists }
    }

    pub fn len(&self) -> usize {
        self.dists.iter().map(|k| k.len()).sum()
    }

    pub fn nodes(&self) -> Vec<Node> {
        let mut result = vec![];
        for (dist, keys) in self.dists.iter().enumerate() {
            for index in 0..keys.len() {
                result.push(self.node(dist, index));
            }
        }
        sort_by_id(&mut result);
        result
    }

    pub fn node(&self, dist: usize, index: usize) -> Node {
        let key = &self.dists[dist][index];
        let mut rec = Record::default();
        rec.set(&enr::Ip(IpAddr::from([127, (dist >> 8) as u8, dist as u8, index as u8])));
        rec.set(&enr::Udp(5000));
        sign_v4(&mut rec, key).unwrap();
        Node::new(valid_schemes(), &rec).unwrap()
    }

    pub fn node_by_addr(&self, addr: &SocketAddr) -> (Node, PrivateKey) {
        let IpAddr::V4(ip) = addr.ip() else { panic!("v4 only") };
        let o = ip.octets();
        let dist = ((o[1] as usize) << 8) + o[2] as usize;
        let index = o[3] as usize;
        (self.node(dist, index), self.dists[dist][index].clone())
    }

    pub fn nodes_at_distance(&self, dist: i64) -> Vec<v4wire::Node> {
        if dist < 0 || dist as usize >= self.dists.len() {
            return vec![];
        }
        let d = dist as usize;
        (0..self.dists[d].len()).map(|i| node_to_rpc(&DNode::wrap(&self.node(d, i)))).collect()
    }

    /// Go `neighborsAtDistances`.
    pub fn neighbors_at_distances(&self, base: &Node, distances: &[usize], elems: usize) -> Vec<Node> {
        let mut result = vec![];
        for d in 0..self.dists.len() {
            for i in 0..self.dists[d].len() {
                let n = self.node(d, i);
                let dd = log_dist(&base.id(), &n.id());
                if distances.contains(&(dd as usize)) {
                    result.push(n);
                    if result.len() >= elems {
                        return result;
                    }
                }
            }
        }
        result
    }

    pub fn closest(&self, n: usize) -> Vec<Node> {
        let mut nodes = vec![];
        for d in 0..self.dists.len() {
            for i in 0..self.dists[d].len() {
                nodes.push(self.node(d, i));
            }
        }
        let t = self.target.id();
        nodes.sort_by(|a, b| dist_cmp(&t, &a.id(), &b.id()).cmp(&0));
        nodes.truncate(n);
        nodes
    }
}

pub(crate) fn sort_by_id(nodes: &mut [Node]) {
    nodes.sort_by(|a, b| a.id().0.cmp(&b.id().0));
}

/// Go `checkNodesEqual`: same nodes (ID and IP) in the same order.
pub(crate) fn check_nodes_equal(got: &[Node], want: &[Node]) -> Result<(), String> {
    if got.len() == want.len() && got.iter().zip(want).all(|(a, b)| a.id() == b.id() && a.ip() == b.ip()) {
        return Ok(());
    }
    let mut out = format!("got {} nodes:\n", got.len());
    for n in got {
        out += &format!("  {} {}\n", n.id(), n);
    }
    out += &format!("want {}:\n", want.len());
    for n in want {
        out += &format!("  {} {}\n", n.id(), n);
    }
    Err(out)
}

/// Go `serveTestnet`. Returns when the pipe is closed.
pub(crate) async fn serve_testnet(pipe: Arc<DgramPipe>, udp: UdpV4, testnet: Arc<PreminedTestnet>) {
    loop {
        // Like Go's waitPacketOut, a receive timeout is an error but the loop carries on.
        let (p, to, hash) = match pipe.receive_packet().await {
            Ok(Some(r)) => r,
            Ok(None) => return,
            Err(_) => continue,
        };
        let (n, key) = testnet.node_by_addr(&to);
        match p {
            Packet::Ping(_) => {
                UdpTest::inject(&udp, &key, to, Packet::Pong(v4wire::Pong { expiration: future_exp(), reply_tok: hash, ..Default::default() })).await;
            }
            Packet::Findnode(_) => {
                let dist = log_dist(&n.id(), &testnet.target.id()) as i64;
                let nodes = testnet.nodes_at_distance(dist - 1);
                UdpTest::inject(&udp, &key, to, Packet::Neighbors(v4wire::Neighbors { expiration: future_exp(), nodes, ..Default::default() })).await;
            }
            _ => {}
        }
    }
}

/// Go `checkLookupResults`: verifies that the results of a lookup are the closest nodes to the
/// testnet's target.
pub(crate) fn check_lookup_results(tn: &PreminedTestnet, results: &[Node]) {
    let wrapped: Vec<DNode> = results.iter().map(DNode::wrap).collect();
    assert!(!has_duplicates(&wrapped), "result set contains duplicate entries");
    assert!(sorted_by_distance_to(&tn.target.id(), &wrapped), "result set not sorted by distance to target");
    let want = tn.closest(results.len());
    if let Err(e) = check_nodes_equal(results, &want) {
        panic!("{e}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn udpv4_lookup() {
    let test = UdpTest::new().await;
    let tn = Arc::new(PreminedTestnet::lookup_testnet());

    // Lookup on empty table returns no nodes.
    let target_key = v4wire::decode_pubkey(&tn.target).unwrap();
    let results = test.udp.lookup_pubkey(&target_key).await;
    assert!(results.is_empty(), "lookup on empty table returned {} results", results.len());

    // Seed table with initial node.
    fill_table(&test.table, &[DNode::wrap(&tn.node(256, 0))]);

    // Start the lookup and answer lookup packets.
    let server = tokio::spawn(serve_testnet(test.pipe.clone(), test.udp.clone(), tn.clone()));
    let results = tokio::time::timeout(Duration::from_secs(60), test.udp.lookup_pubkey(&target_key)).await.expect("lookup timed out");
    test.close().await;
    let _ = server.await;

    // Verify result nodes.
    assert_eq!(results.len(), BUCKET_SIZE, "wrong number of results");
    check_lookup_results(&tn, &results);
}

fn seed_bootnodes(test: &UdpTest, tn: &PreminedTestnet) {
    let boot: Vec<DNode> = (0..tn.dists[256].len()).map(|i| DNode::wrap(&tn.node(256, i))).collect();
    fill_table(&test.table, &boot);
}

#[tokio::test(flavor = "multi_thread")]
async fn udpv4_lookup_iterator() {
    let test = UdpTest::new().await;
    let tn = Arc::new(PreminedTestnet::lookup_testnet());
    seed_bootnodes(&test, &tn);
    let server = tokio::spawn(serve_testnet(test.pipe.clone(), test.udp.clone(), tn.clone()));

    // Create the iterator and collect the nodes it yields.
    let iter = test.udp.random_nodes();
    let limit = tn.len();
    let seen = tokio::task::spawn_blocking(move || {
        let mut seen: HashMap<ID, Node> = HashMap::new();
        while seen.len() < limit && iter.next() {
            let n = iter.node().unwrap();
            seen.insert(n.id(), n);
        }
        iter.close();
        seen
    })
    .await
    .unwrap();

    // Check that all nodes in lookupTestnet were seen by the iterator.
    let mut results: Vec<Node> = seen.into_values().collect();
    sort_by_id(&mut results);
    check_nodes_equal(&results, &tn.nodes()).unwrap();
    test.close().await;
    let _ = server.await;
}

/// `TestUDPv4_LookupIteratorClose` checks that lookupIterator ends when its Close method is
/// called.
#[tokio::test(flavor = "multi_thread")]
async fn udpv4_lookup_iterator_close() {
    let test = UdpTest::new().await;
    let tn = Arc::new(PreminedTestnet::lookup_testnet());
    seed_bootnodes(&test, &tn);
    let server = tokio::spawn(serve_testnet(test.pipe.clone(), test.udp.clone(), tn.clone()));

    let it = test.udp.random_nodes();
    tokio::task::spawn_blocking(move || {
        assert!(it.next() && it.node().is_some(), "iterator didn't return any node");
        it.close();
        let mut ncalls = 0;
        while ncalls < 100 && it.next() {
            assert!(it.node().is_some(), "iterator returned Node() == nil node after Next() == true");
            ncalls += 1;
        }
        assert!(!it.next(), "Next() == true after close and {ncalls} more calls");
        assert!(it.node().is_none(), "iterator returned non-nil node after close and {ncalls} more calls");
    })
    .await
    .unwrap();
    test.close().await;
    let _ = server.await;
}

#[allow(dead_code)]
fn _unused(_: UdpAddr) {}
