//! Ports of `ethash_test.go`, `sealer_test.go` and `consensus_test.go`.

use super::*;
use crate::{Engine, PoW};
use quorum_common::{Address, Hash, U256};
use quorum_types::{Block, Header};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

fn header(number: u64, difficulty: u64) -> Header {
    Header { number: U256::from(number), difficulty: U256::from(difficulty), ..Default::default() }
}

fn tmpdir(name: &str) -> PathBuf {
    let mut rnd = [0u8; 8];
    getrandom::getrandom(&mut rnd).unwrap();
    let d = std::env::temp_dir().join(format!("ethash-{name}-{}", u64::from_le_bytes(rnd)));
    std::fs::create_dir_all(&d).unwrap();
    d
}

// Tests that ethash works correctly in test mode.
#[test]
fn test_mode() {
    let mut h = header(1, 100);
    let ethash = Ethash::new_tester(Vec::new(), false);

    let (tx, rx) = channel();
    ethash.seal_inner(None, Arc::new(Block::new_with_header(&h)), Some(tx), None).expect("failed to seal block");
    let block = rx.recv_timeout(Duration::from_secs(4)).expect("sealing result timeout");
    h.nonce = quorum_types::encode_nonce(block.nonce());
    h.mix_digest = block.mix_digest();
    ethash.verify_seal(None, &h, false).expect("unexpected verification error");
    ethash.close_engine();
}

// This test checks that cache lru logic doesn't crash under load. It reproduces
// https://github.com/ethereum/go-ethereum/issues/14943
#[test]
fn cache_file_evict() {
    let tmp = tmpdir("evict");
    let config = Config { caches_in_mem: 3, caches_on_disk: 10, cache_dir: tmp.to_str().unwrap().to_string(), pow_mode: Mode::Test, ..Default::default() };
    let e = Ethash::new(config, Vec::new(), false);

    let workers = 8;
    let epochs = 100u64;
    let mut handles = Vec::new();
    for i in 0..workers {
        let e = e.clone();
        handles.push(std::thread::spawn(move || verify_test(&e, i, epochs)));
    }
    for h in handles {
        h.join().unwrap();
    }
    e.close_engine();
    let _ = std::fs::remove_dir_all(tmp);
}

fn verify_test(e: &Ethash, worker_index: u64, epochs: u64) {
    const WIGGLE: i64 = 4 * EPOCH_LENGTH as i64;
    // a small deterministic generator in place of rand.New(rand.NewSource(workerIndex))
    let mut state = worker_index.wrapping_mul(0x9e3779b97f4a7c15).wrapping_add(1);
    for epoch in 0..epochs {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let r = ((state >> 33) as i64) % WIGGLE;
        let mut block = epoch as i64 * EPOCH_LENGTH as i64 - WIGGLE / 2 + r;
        if block < 0 {
            block = 0;
        }
        let h = header(block as u64, 100);
        let _ = e.verify_seal(None, &h, false);
    }
}

#[test]
fn remote_sealer() {
    let ethash = Ethash::new_tester(Vec::new(), false);
    let api = Api { ethash: ethash.clone() };
    assert_eq!(api.get_work().unwrap_err(), ERR_NO_MINING_WORK(), "expect to return an error indicate there is no mining work");
    let h = header(1, 100);
    let block = Arc::new(Block::new_with_header(&h));
    let sealhash = ethash.seal_hash_of(&h);

    // Push new work.
    let (tx, _rx) = channel();
    ethash.seal_inner(None, block, Some(tx.clone()), None).unwrap();

    let work = api.get_work().expect("expect to return a mining work has same hash");
    assert_eq!(work[0], sealhash.to_hex(), "expect to return a mining work has same hash");

    assert!(!api.submit_work(Default::default(), sealhash, Hash::ZERO), "expect to return false when submit a fake solution");
    // Push new block with same block number to replace the original one.
    let h = header(1, 1000);
    let block = Arc::new(Block::new_with_header(&h));
    let sealhash = ethash.seal_hash_of(&h);
    ethash.seal_inner(None, block, Some(tx), None).unwrap();

    let work = api.get_work().unwrap();
    assert_eq!(work[0], sealhash.to_hex(), "expect to return the latest pushed work");
    ethash.close_engine();
}

#[test]
fn hashrate() {
    let rates = [100u64, 200, 300];
    let ids = [Hash::from_hex_lossy("a"), Hash::from_hex_lossy("b"), Hash::from_hex_lossy("c")];
    let ethash = Ethash::new_tester(Vec::new(), false);

    assert_eq!(ethash.hashrate(), 0.0, "expect the result should be zero");

    let api = Api { ethash: ethash.clone() };
    let mut expect = 0u64;
    for i in 0..rates.len() {
        assert!(api.submit_hashrate(quorum_common::hexutil::Uint64(rates[i]), ids[i]), "remote miner submit hashrate failed");
        expect += rates[i];
    }
    assert_eq!(ethash.hashrate(), expect as f64, "expect total hashrate should be same");
    ethash.close_engine();
}

#[test]
fn closed_remote_sealer() {
    let ethash = Ethash::new_tester(Vec::new(), false);
    std::thread::sleep(Duration::from_secs(1)); // ensure exit channel is listening
    ethash.close_engine();

    let api = Api { ethash: ethash.clone() };
    assert_eq!(api.get_work().unwrap_err(), ERR_ETHASH_STOPPED(), "expect to return an error to indicate ethash is stopped");
    assert!(!api.submit_hashrate(quorum_common::hexutil::Uint64(100), Hash::from_hex_lossy("a")), "expect to return false when submit hashrate to a stopped ethash");
}

// ---- sealer_test.go ----

/// A tiny HTTP server capturing the bodies of POSTed notifications (Go `httptest.NewServer`).
fn sink_server() -> (String, Receiver<Vec<u8>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        for conn in listener.incoming() {
            let mut conn = match conn {
                Ok(c) => c,
                Err(_) => return,
            };
            let tx = tx.clone();
            std::thread::spawn(move || {
                let mut r = BufReader::new(conn.try_clone().unwrap());
                let mut len = 0usize;
                loop {
                    let mut line = String::new();
                    if r.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0u8; len];
                r.read_exact(&mut body).unwrap();
                let _ = tx.send(body);
                let _ = conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            });
        }
    });
    (url, rx)
}

// Tests whether remote HTTP servers are correctly notified of new work.
#[test]
fn remote_notify() {
    let (url, sink) = sink_server();
    let ethash = Ethash::new_tester(vec![url], false);

    // Stream a work task and ensure the notification bubbles out.
    let h = header(1, 100);
    let block = Arc::new(Block::new_with_header(&h));

    ethash.seal_inner(None, block, None, None).unwrap();
    let blob = sink.recv_timeout(Duration::from_secs(3)).expect("notification timed out");
    let work: Vec<String> = serde_json::from_slice(&blob).unwrap();
    assert_eq!(work[0], ethash.seal_hash_of(&h).to_hex(), "work packet hash mismatch");
    assert_eq!(work[1], Hash::from_slice(&seed_hash(1)).to_hex(), "work packet seed mismatch");
    let target = (quorum_common::math::num_bigint::BigInt::from(1) << 256usize) / quorum_common::math::num_bigint::BigInt::from(100);
    assert_eq!(work[2], Hash::from_slice(&target.to_bytes_be().1).to_hex(), "work packet target mismatch");
    ethash.close_engine();
}

// Tests whether remote HTTP servers are correctly notified of new work. (Full pending block body / --miner.notify.full)
#[test]
fn remote_notify_full() {
    let (url, sink) = sink_server();
    let ethash = Ethash::new(Config { pow_mode: Mode::Test, notify_full: true, ..Default::default() }, vec![url], false);

    let h = header(1, 100);
    let block = Arc::new(Block::new_with_header(&h));
    ethash.seal_inner(None, block, None, None).unwrap();
    let blob = sink.recv_timeout(Duration::from_secs(3)).expect("notification timed out");
    let work: serde_json::Value = serde_json::from_slice(&blob).unwrap();
    assert_eq!(work["number"], "0x1", "pending block number mismatch");
    assert_eq!(work["difficulty"], "0x64", "pending block difficulty mismatch");
    ethash.close_engine();
}

// Tests that pushing work packages fast to the miner doesn't cause any data race issues in
// the notifications.
#[test]
fn remote_multi_notify() {
    multi_notify(false);
}

// Same, with the full pending block body (--miner.notify.full).
#[test]
fn remote_multi_notify_full() {
    multi_notify(true);
}

fn multi_notify(full: bool) {
    let (url, sink) = sink_server();
    let ethash = Ethash::new(Config { pow_mode: Mode::Test, notify_full: full, ..Default::default() }, vec![url], false);

    // Provide a results reader. Otherwise the unread results will be logged asynchronously.
    let (results_tx, results_rx) = channel();

    // Stream a lot of work task and ensure all the notifications bubble out.
    for i in 0..64u64 {
        let block = Arc::new(Block::new_with_header(&header(i, 100)));
        ethash.seal_inner(None, block, Some(results_tx.clone()), None).unwrap();
    }
    for i in 0..64 {
        sink.recv_timeout(Duration::from_secs(10)).unwrap_or_else(|_| panic!("notification {i} timed out"));
        results_rx.recv_timeout(Duration::from_secs(10)).unwrap_or_else(|_| panic!("result {i} timed out"));
    }
    ethash.close_engine();
}

// Tests whether stale solutions are correctly processed.
#[test]
fn stale_submission() {
    let ethash = Ethash::new_tester(Vec::new(), true);
    let api = Api { ethash: ethash.clone() };

    let fake_nonce = quorum_types::BlockNonce([0x01, 0x02, 0x03, 0, 0, 0, 0, 0]);
    let fake_digest = Hash::from_hex_lossy("deadbeef");
    let h = |parent: u8, number: u64, diff: u64| Header { parent_hash: Hash::from_slice(&[parent]), number: U256::from(number), difficulty: U256::from(diff), ..Default::default() };

    let testcases: Vec<(Vec<Header>, usize, bool)> = vec![
        // Case1: submit solution for the latest mining package
        (vec![h(0xa, 1, 100000000)], 0, true),
        // Case2: submit solution for the previous package but have same parent.
        (vec![h(0xb, 2, 100000000), h(0xb, 2, 100000001)], 0, true),
        // Case3: submit stale but acceptable solution
        (vec![h(0xc, 3, 100000000), h(0xd, 9, 100000000)], 0, true),
        // Case4: submit very old solution
        (vec![h(0xe, 10, 100000000), h(0xf, 17, 100000000)], 0, false),
    ];
    let (results_tx, results_rx) = channel();

    for (id, (headers, submit_index, submit_res)) in testcases.iter().enumerate() {
        for hd in headers {
            ethash.seal_inner(None, Arc::new(Block::new_with_header(hd)), Some(results_tx.clone()), None).unwrap();
        }
        let res = api.submit_work(fake_nonce, ethash.seal_hash_of(&headers[*submit_index]), fake_digest);
        assert_eq!(res, *submit_res, "case {} submit result mismatch", id + 1);
        if !*submit_res {
            continue;
        }
        let res = results_rx.recv_timeout(Duration::from_secs(1)).unwrap_or_else(|_| panic!("case {} fetch ethash result timeout", id + 1));
        let want = &headers[*submit_index];
        let rh = res.header();
        assert_eq!(rh.nonce, fake_nonce, "case {} block nonce mismatch", id + 1);
        assert_eq!(rh.mix_digest, fake_digest, "case {} block digest mismatch", id + 1);
        assert_eq!(rh.difficulty, want.difficulty, "case {} block difficulty mismatch", id + 1);
        assert_eq!(rh.number, want.number, "case {} block number mismatch", id + 1);
        assert_eq!(rh.parent_hash, want.parent_hash, "case {} block parent hash mismatch", id + 1);
    }
    ethash.close_engine();
}

// ---- consensus_test.go ----

#[test]
fn calc_difficulty_basic_tests() {
    // tests/testdata/BasicTests/difficulty.json of ethereum/tests
    let dir = std::env::var("QUORUM_ETHEREUM_TESTS").unwrap_or_else(|_| "/Users/henry/source/quorum-rs-toolchain/ethereum-tests".to_string());
    let path = Path::new(&dir).join("BasicTests").join("difficulty.json");
    // rule 11: a missing fixture is a failure, not a pass
    let data = std::fs::read(&path).unwrap_or_else(|e| panic!("fixture {} is missing ({e}); set QUORUM_ETHEREUM_TESTS to a checkout of ethereum/tests", path.display()));
    let tests: std::collections::BTreeMap<String, serde_json::Value> = serde_json::from_slice(&data).unwrap();
    let config = quorum_params::ChainConfig { homestead_block: Some(U256::from(1150000u64)), ..Default::default() };
    assert!(!tests.is_empty());
    for (name, t) in tests {
        // Go's encoding/json matches field names case-insensitively
        let s = |k: &str| t.as_object().unwrap().iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).unwrap().1.as_str().unwrap().to_string();
        let p64 = |v: String| if let Some(h) = v.strip_prefix("0x") { u64::from_str_radix(h, 16).unwrap() } else { v.parse::<u64>().unwrap() };
        let p256 = |v: String| quorum_common::math::must_parse_big256(&v);
        let number = p256(s("currentBlocknumber")) - quorum_common::math::num_bigint::BigInt::from(1);
        let parent = Header {
            number: quorum_common::math::bigint_to_u256(&number).unwrap(),
            time: p64(s("parentTimestamp")),
            difficulty: quorum_common::math::bigint_to_u256(&p256(s("parentDifficulty"))).unwrap(),
            ..Default::default()
        };
        let diff = calc_difficulty_big(&config, p64(s("currentTimestamp")), &parent);
        assert_eq!(diff, p256(s("currentDifficulty")), "{name} failed");
    }
}

#[test]
fn difficulty_calculators() {
    use quorum_common::math::num_bigint::BigInt;
    // deterministic generator (the Go test seeds math/rand with 2)
    let mut state = 2u64;
    let mut next = move || {
        state = state.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        z ^ (z >> 31)
    };
    for _ in 0..5000 {
        // 1 to 300 seconds diff
        let time_delta = 1 + (next() as u32 % 3000) as u64;
        let size = 2 + (next() as u32) % 8; // randSlice(2, 10)
        let mut bytes = vec![0u8; size as usize];
        for b in bytes.iter_mut() {
            *b = next() as u8;
        }
        let mut diff = U256::from_be_slice(&bytes);
        if diff < U256::from(131072u64) {
            diff = U256::from(131072u64);
        }
        let mut hd = Header { difficulty: diff, number: U256::from(next() % 50_000_000), time: next().wrapping_sub(time_delta), ..Default::default() };
        if (next() as u32) & 1 == 0 {
            hd.uncle_hash = quorum_types::EMPTY_UNCLE_HASH;
        }
        let bomb_delay = next() % 50_000_000;
        let time = hd.time.wrapping_add(time_delta);
        let calc = make_difficulty_calculator(BigInt::from(bomb_delay));
        let calc256 = make_difficulty_calculator_u256(bomb_delay);
        let pairs: [(BigInt, U256); 3] = [
            (calc_difficulty_frontier(time, &hd), calc_difficulty_frontier_u256(time, &hd)),
            (calc_difficulty_homestead(time, &hd), calc_difficulty_homestead_u256(time, &hd)),
            (calc(time, &hd), calc256(time, &hd)),
        ];
        for (i, (want, have)) in pairs.iter().enumerate() {
            if want.bits() > 256 {
                continue;
            }
            assert_eq!(*want, quorum_common::math::u256_to_bigint(*have), "pair {i}: parent.Number {:x} p.Time {:x} c.Time {:x} bombdelay {bomb_delay}", hd.number, hd.time, time);
        }
    }
}

// Tests that caches generated on disk may be done concurrently (algorithm_test.go).
#[test]
fn concurrent_disk_cache_generation() {
    let cachedir = tmpdir("concurrent");
    // Define a heavy enough block, one from mainnet should do
    let mut hd = Header {
        number: U256::from(3311058u64),
        parent_hash: Hash::from_hex_lossy("0xd783efa4d392943503f28438ad5830b2d5964696ffc285f338585e9fe0a37a05"),
        uncle_hash: Hash::from_hex_lossy("0x1dcc4de8dec75d7aab85b567b6ccd41ad312451b948a7413f0a142fd40d49347"),
        coinbase: Address::from_hex_lossy("0xc0ea08a2d404d3172d2add29a45be56da40e2949"),
        root: Hash::from_hex_lossy("0x77d14e10470b5850332524f8cd6f69ad21f070ce92dca33ab2858300242ef2f1"),
        tx_hash: Hash::from_hex_lossy("0x56e81f171bcc55a6ff8345e692c0f86e5b48e01b996cadc001622fb5e363b421"),
        receipt_hash: Hash::from_hex_lossy("0x56e81f171bcc55a6ff8345e692c0f86e5b48e01b996cadc001622fb5e363b421"),
        difficulty: U256::from(167925187834220u64),
        gas_limit: 4015682,
        gas_used: 0,
        time: 1488928920,
        extra: b"www.bw.com".to_vec(),
        mix_digest: Hash::from_hex_lossy("0x3e140b0784516af5e5ec6730f2fb20cca22f32be399b9e4ad77d32541f798cd0"),
        ..Default::default()
    };
    hd.nonce = quorum_types::encode_nonce(0xf400cd0006070c49);
    let block = Block::new_with_header(&hd);

    // Simulate multiple processes sharing the same datadir
    let mut handles = Vec::new();
    for idx in 0..3 {
        let (dir, hd) = (cachedir.to_str().unwrap().to_string(), block.header());
        handles.push(std::thread::spawn(move || {
            let config = Config { cache_dir: dir, caches_on_disk: 1, ..Default::default() };
            let ethash = Ethash::new(config, Vec::new(), false);
            let r = ethash.verify_seal(None, &hd, false);
            ethash.close_engine();
            (idx, r)
        }));
    }
    for h in handles {
        let (idx, r) = h.join().unwrap();
        r.unwrap_or_else(|e| panic!("proc {idx}: block verification failed: {e}"));
    }
    let _ = std::fs::remove_dir_all(cachedir);
}

#[test]
fn engine_trait_object() {
    // The engine is usable as `Arc<dyn Engine>`/`Arc<dyn PoW>`.
    let e: Arc<dyn PoW> = Ethash::new_faker();
    assert_eq!(e.hashrate(), 0.0);
    assert_eq!(e.protocol(), crate::eth_protocol());
    assert_eq!(e.author(&header(1, 1)).unwrap(), Address::default());
    e.close().unwrap();
}
