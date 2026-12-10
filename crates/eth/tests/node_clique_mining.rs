//! A Rust node and a Go node are the two signers of a clique network (period 1 s). With two
//! signers a signer may not seal two blocks in a row, so the chain only advances while each
//! node receives the other's block as soon as it is sealed: this exercises the mined-block loop
//! (`NewBlock` propagation and `NewBlockHashes` announcement), the block fetcher import path and
//! the transaction broadcast in both directions, and not the downloader.

mod common;

use common::geth::*;
use common::{addr_of, ACC1_KEY, ACC2_KEY, TEST_KEY};
use common::node::*;
use quorum_common::{Address, Hash, U256};
use quorum_p2p::enode::Node;
use quorum_types::{sign_tx, EIP155Signer, Transaction};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

const NETWORK: u64 = 2026;
const DEADLINE: u64 = 170;

fn addr_hex(a: &Address) -> String {
    hex::encode(a.0)
}

fn hash_of(v: &Value) -> Hash {
    Hash::from_slice(&hex::decode(v.as_str().unwrap().trim_start_matches("0x")).unwrap())
}

fn tail(go: &Geth) -> String {
    format!("Go log tail:\n{}", go.log().lines().rev().take(30).collect::<Vec<_>>().join("\n"))
}

fn transfer(key_hex: &str, nonce: u64, to: Address) -> Arc<Transaction> {
    let key = quorum_crypto::hex_to_ecdsa(key_hex).unwrap();
    let t = Transaction::new_transaction(nonce, to, U256::from(1000u64), 21000, U256::ZERO, vec![]); // Quorum: gas price must be 0
    Arc::new(sign_tx(&t, &EIP155Signer::new(Some(U256::from(NETWORK))), &key).unwrap())
}

#[test]
fn clique_two_signers_alternate_through_broadcast() {
    let name = "clique_two_signers_alternate_through_broadcast";
    if skip_without_go_oracle(name) {
        return;
    }
    run_test(async {
        tokio::time::timeout(Duration::from_secs(DEADLINE - 10), async {
            // keys and the genesis with both signers (sorted ascending, as clique requires)
            let go_key_bytes: [u8; 32] = {
                let mut b = [0u8; 32];
                getrandom::fill(&mut b).unwrap();
                b[0] |= 1;
                b
            };
            let go_key_hex = hex::encode(go_key_bytes);
            let go_key = quorum_crypto::hex_to_ecdsa(&go_key_hex).unwrap();
            let go_addr = quorum_crypto::pubkey_to_address(&go_key.public_key());
            let rs_key = quorum_crypto::generate_key();
            let rs_addr = quorum_crypto::pubkey_to_address(&rs_key.public_key());
            let mut signers = [go_addr, rs_addr];
            signers.sort_by_key(|a| a.0);
            let extra = format!("0x{}{}{}{}", "00".repeat(32), addr_hex(&signers[0]), addr_hex(&signers[1]), "00".repeat(65));
            let funded = |k: &str| format!("0x{}", addr_hex(&addr_of(k)));
            let genesis = json!({
                "config": {"chainId": NETWORK, "homesteadBlock": 0, "eip150Block": 0, "eip155Block": 0, "eip158Block": 0, "byzantiumBlock": 0,
                           "constantinopleBlock": 0, "petersburgBlock": 0, "istanbulBlock": 0, "isQuorum": true, "clique": {"period": 1, "epoch": 30000}},
                "difficulty": "0x1", "gasLimit": "0x2faf080", "timestamp": "0x5f5e1000", "extraData": extra,
                "alloc": { funded(TEST_KEY): {"balance": "0x56bc75e2d63100000"}, funded(ACC1_KEY): {"balance": "0x56bc75e2d63100000"} }
            });
            let root = short_dir("clq");
            let genesis_file = root.join("genesis.json");
            std::fs::write(&genesis_file, genesis.to_string()).unwrap();
            let genesis_file = genesis_file.to_str().unwrap().to_string();

            // the Go signer: datadir, keystore with its key, mining
            let datadir = root.join("go");
            let geth = geth_path();
            let ok = |o: std::process::Output, what: &str| assert!(o.status.success(), "{what}: {}", String::from_utf8_lossy(&o.stderr));
            ok(std::process::Command::new(&geth).env("PRIVATE_CONFIG", "ignore").args(["--datadir", datadir.to_str().unwrap(), "init", &genesis_file]).output().unwrap(), "geth init");
            let (keyfile, pwfile) = (root.join("key"), root.join("pw"));
            std::fs::write(&keyfile, &go_key_hex).unwrap();
            std::fs::write(&pwfile, "pw").unwrap();
            ok(
                std::process::Command::new(&geth).env("PRIVATE_CONFIG", "ignore").args(["--datadir", datadir.to_str().unwrap(), "account", "import", "--password", pwfile.to_str().unwrap(), keyfile.to_str().unwrap()]).output().unwrap(),
                "geth account import",
            );
            let go_addr_s = format!("0x{}", addr_hex(&go_addr));
            let go = Geth::start_on(
                &datadir,
                root.clone(),
                &[
                    "--networkid", &NETWORK.to_string(), "--syncmode", "full", "--allow-insecure-unlock", "--unlock", &go_addr_s, "--password", pwfile.to_str().unwrap(),
                    "--mine", "--miner.threads", "1", "--miner.etherbase", &go_addr_s,
                ],
            );
            go.set_deadline(Duration::from_secs(DEADLINE));

            // the Rust signer
            let rs = start_rust_clique_miner(&genesis_file, NETWORK, "quorum-rs-signer", rs_key).await;
            rs.server.add_peer(Node::must_parse(&go.enode_url())).await;

            // transactions into both pools while the chain runs (Rust pool -> Go, Go RPC -> Rust)
            let sink = addr_of(ACC2_KEY);
            let rust_txs: Vec<_> = (0..4).map(|n| transfer(TEST_KEY, n, sink)).collect();
            let go_txs: Vec<_> = (0..4).map(|n| transfer(ACC1_KEY, n, sink)).collect();
            for r in rs.txpool.add_remotes(rust_txs.clone()) {
                r.expect("Rust pool accepts the transaction");
            }
            for tx in &go_txs {
                let raw = format!("0x{}", hex::encode(quorum_rlp::encode(&**tx)));
                let h = go.rpc("eth_sendRawTransaction", json!([raw]));
                assert_eq!(hash_of(&h), tx.hash());
            }

            // both advance to the target; the Go side's number is the reference
            let target = 14u64;
            let mut best = 0;
            let mut last = std::time::Instant::now();
            while rs.head() < target || go.block_number() < target {
                tokio::time::sleep(Duration::from_millis(300)).await;
                let n = rs.head().min(go.block_number());
                if n > best {
                    best = n;
                    last = std::time::Instant::now();
                }
                assert!(last.elapsed() < Duration::from_secs(45), "the network stalled at Rust {} / Go {}; {}", rs.head(), go.block_number(), tail(&go));
            }
            // compare the chains up to the lower head
            let top = rs.head().min(go.block_number());
            let mut by_rs = 0;
            let mut by_go = 0;
            let mut prev_signer: Option<Address> = None;
            for n in 1..=top {
                let g = go.rpc("eth_getBlockByNumber", json!([format!("{n:#x}"), false]));
                let b = rs.chain.get_block_by_number(n).unwrap_or_else(|| panic!("Rust has no block {n}"));
                assert_eq!(b.hash(), hash_of(&g["hash"]), "block {n} differs between the nodes; {}", tail(&go));
                let signer = rs.chain.engine().author(&b.header()).expect("signer");
                assert_ne!(Some(signer), prev_signer, "block {n}: a signer sealed two blocks in a row");
                prev_signer = Some(signer);
                if signer == rs_addr {
                    by_rs += 1;
                } else {
                    assert_eq!(signer, go_addr);
                    by_go += 1;
                }
            }
            println!("{top} blocks: {by_rs} sealed by Rust, {by_go} by Go; Rust imported {} blocks through the fetcher and ran {} sync cycles", rs.handler.fetcher_imports(), rs.handler.sync_cycles());
            assert!(by_rs >= 3 && by_go >= 3, "both nodes sealed blocks (Rust {by_rs}, Go {by_go})");
            // the Go-sealed blocks reached Rust as propagated/announced blocks, not by the downloader
            assert!(rs.handler.fetcher_imports() as usize + 2 >= by_go, "Rust imported only {} blocks through the fetcher for {by_go} Go-sealed blocks", rs.handler.fetcher_imports());

            // all transactions made it into the (common) chain
            let mut pending: Vec<Hash> = rust_txs.iter().chain(go_txs.iter()).map(|t| t.hash()).collect();
            let deadline = std::time::Instant::now() + Duration::from_secs(40);
            while !pending.is_empty() {
                pending.retain(|h| {
                    let r = go.rpc("eth_getTransactionReceipt", json!([format!("{h:#x}")]));
                    if r.is_null() {
                        return true;
                    }
                    // the same inclusion on the Rust chain
                    let n = u64::from_str_radix(r["blockNumber"].as_str().unwrap().trim_start_matches("0x"), 16).unwrap();
                    let b = rs.chain.get_block_by_number(n);
                    match b {
                        Some(b) => {
                            assert!(b.transactions().iter().any(|t| t.hash() == *h), "tx {h:x} is in Go's block {n} but not in Rust's");
                            false
                        }
                        None => true,
                    }
                });
                if !pending.is_empty() {
                    assert!(std::time::Instant::now() < deadline, "transactions not included on both nodes: {pending:?}; {}", tail(&go));
                    tokio::time::sleep(Duration::from_millis(400)).await;
                }
            }
            rs.miner.as_ref().unwrap().stop();
            rs.stop().await;
        })
        .await
        .unwrap_or_else(|_| panic!("{name}: deadline exceeded"))
    })
}
