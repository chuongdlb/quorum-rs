//! The minter's header and seal rules against the 449 blocks the Go raft minter wrote into D4:
//! every block is recomputed from its parent (difficulty from the block's nanosecond time, gas
//! limit, coinbase, extra = 32 zero bytes + RLP `[hex raftId, signature]` over the pre-seal header
//! hash, signed by the node key). The faker engine never verifies these fields, so only this
//! comparison catches a mismatch.

mod common;

use common::*;
use quorum_common::U256;
use quorum_raft::minter::{build_extra_seal, EXTRA_VANITY};

#[test]
fn d4_blocks_follow_the_minter_rules() {
    if no_go_oracle() {
        println!("skipped: QUORUM_NO_GO_ORACLE=1");
        return;
    }
    let dir = extract_datadir("D4-raft").unwrap();
    let (_db, chain) = open_chain(&dir);
    let cfg = chain.config().clone();
    let head = chain.current_block().number_u64();
    assert_eq!(head, 449, "D4 head");
    let key = quorum_crypto::load_ecdsa(dir.join("geth/nodekey")).expect("nodekey");
    let node_addr = quorum_crypto::pubkey_to_address(&key.public_key());

    let (floor, ceil) = (700_000_000u64, 800_000_000u64);
    let mut checked = 0;
    let mut coinbases = std::collections::BTreeSet::new();
    let mut gas_limits = std::collections::BTreeSet::new();
    for n in 1..=head {
        let b = chain.get_block_by_number(n).unwrap();
        let parent = chain.get_block_by_number(n - 1).unwrap();
        let h = b.header();
        assert_eq!(h.parent_hash, parent.hash(), "block {n} parent");
        // difficulty from the nanosecond timestamp
        assert!(h.time > parent.time(), "block {n} time {} not after parent {}", h.time, parent.time());
        assert!(h.time > 1_000_000_000_000_000_000, "block {n} time is in nanoseconds");
        assert_eq!(h.difficulty, quorum_consensus::ethash::calc_difficulty(&cfg, h.time, &parent.header()), "block {n} difficulty");
        // gas limit
        let min = cfg.get_miner_min_gas_limit(&h.number, quorum_params::DEFAULT_MIN_GAS_LIMIT);
        assert_eq!(h.gas_limit, quorum_core::block_validator::calc_gas_limit(&parent, min, floor, ceil), "block {n} gas limit");
        gas_limits.insert(h.gas_limit);
        // coinbase
        coinbases.insert(h.coinbase);
        if !cfg.is_gas_price_enabled(&h.number) {
            assert_eq!(h.coinbase, quorum_common::Address::default(), "block {n} coinbase before the gas price is enabled");
        }
        // extra: 32 bytes of vanity then the RLP seal
        assert!(h.extra.len() > EXTRA_VANITY, "block {n} extra");
        assert!(h.extra[..EXTRA_VANITY].iter().all(|x| *x == 0), "block {n} vanity");
        let seal = &h.extra[EXTRA_VANITY..];
        // [raftId, signature]
        let mut unsealed = h.clone();
        // Go hashes the header before NewBlock fills the uncle, transaction and receipt hashes and
        // the bloom, and before the seal is put in Extra
        unsealed.extra = Vec::new();
        unsealed.uncle_hash = Default::default();
        unsealed.tx_hash = Default::default();
        unsealed.receipt_hash = Default::default();
        unsealed.bloom = Default::default();
        let sealed_hash = unsealed.hash();
        // the signer recovers to the node key and the seal is reproduced byte for byte
        let rebuilt = build_extra_seal(&sealed_hash, &key, 1);
        assert_eq!(hex_enc(&rebuilt), hex_enc(seal), "block {n}: seal differs from what the Rust minter would write");
        let sig = &rebuilt[rebuilt.len() - 65..];
        let pk = quorum_crypto::sig_to_pub(sealed_hash.as_bytes(), sig).expect("recover");
        assert_eq!(quorum_crypto::pubkey_to_address(&pk), node_addr, "block {n} signer");
        checked += 1;
    }
    println!("checked {checked} blocks; coinbases {coinbases:?}; gas limits {} distinct, first {:?}", gas_limits.len(), gas_limits.iter().next());
    let _ = U256::ZERO;
}
