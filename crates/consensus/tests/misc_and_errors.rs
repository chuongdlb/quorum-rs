use quorum_common::{Hash, U256};
use quorum_consensus::misc::*;
use quorum_consensus::{Error, Signal};
use quorum_params::{dao_fork_block_extra, ChainConfig};
use quorum_types::Header;
use std::time::Duration;

fn dao_config(support: bool) -> ChainConfig {
    ChainConfig { dao_fork_block: Some(U256::from(100u64)), dao_fork_support: support, ..Default::default() }
}

fn header(n: u64, extra: Vec<u8>) -> Header {
    Header { number: U256::from(n), extra, ..Default::default() }
}

#[test]
fn dao_header_extra_data() {
    // No DAO block configured: everything passes.
    assert!(verify_dao_header_extra_data(&ChainConfig::default(), &header(100, vec![1])).is_ok());
    // Pro-fork: blocks in [100, 110) need the DAO extra; others are unconstrained.
    let pro = dao_config(true);
    assert!(verify_dao_header_extra_data(&pro, &header(99, vec![])).is_ok());
    assert!(verify_dao_header_extra_data(&pro, &header(110, vec![])).is_ok());
    for n in 100..110 {
        assert_eq!(verify_dao_header_extra_data(&pro, &header(n, vec![])).unwrap_err(), ERR_BAD_PRO_DAO_EXTRA());
        assert!(verify_dao_header_extra_data(&pro, &header(n, dao_fork_block_extra())).is_ok());
    }
    // No-fork: blocks in the range must NOT carry the DAO extra.
    let no = dao_config(false);
    assert_eq!(verify_dao_header_extra_data(&no, &header(105, dao_fork_block_extra())).unwrap_err(), ERR_BAD_NO_DAO_EXTRA());
    assert!(verify_dao_header_extra_data(&no, &header(105, vec![])).is_ok());
    assert!(verify_dao_header_extra_data(&no, &header(111, dao_fork_block_extra())).is_ok());
    assert_eq!(ERR_BAD_PRO_DAO_EXTRA().to_string(), "bad DAO pro-fork extra-data");
    assert_eq!(ERR_BAD_NO_DAO_EXTRA().to_string(), "bad DAO no-fork extra-data");
    assert_ne!(ERR_BAD_PRO_DAO_EXTRA(), ERR_BAD_NO_DAO_EXTRA());
}

#[test]
fn fork_hashes() {
    let h = header(5, vec![]);
    let mut cfg = ChainConfig { eip150_block: Some(U256::from(5u64)), ..Default::default() };
    // zero hash: not checked
    assert!(verify_fork_hashes(&cfg, &h, false).is_ok());
    cfg.eip150_hash = h.hash();
    assert!(verify_fork_hashes(&cfg, &h, false).is_ok());
    cfg.eip150_hash = Hash([7; 32]);
    let e = verify_fork_hashes(&cfg, &h, false).unwrap_err();
    assert_eq!(e.to_string(), format!("homestead gas reprice fork: have 0x{}, want 0x{}", hex::encode(h.hash().0), "07".repeat(32)));
    // uncles and other heights are ignored
    assert!(verify_fork_hashes(&cfg, &h, true).is_ok());
    assert!(verify_fork_hashes(&cfg, &header(6, vec![]), false).is_ok());
}

#[test]
fn sentinels() {
    assert_eq!(Error::UnknownAncestor.to_string(), "unknown ancestor");
    assert_eq!(Error::PrunedAncestor.to_string(), "pruned ancestor");
    assert_eq!(Error::FutureBlock.to_string(), "block in the future");
    assert_eq!(Error::InvalidNumber.to_string(), "invalid block number");
    assert_eq!(Error::FutureBlock, quorum_consensus::ERR_FUTURE_BLOCK);
    let a = Error::msg("x");
    assert_eq!(a, a.clone());
    assert_ne!(a, Error::msg("x")); // errors.New: distinct identity
}

#[test]
fn signal() {
    let s = Signal::new();
    assert!(!s.is_closed());
    assert!(!s.wait_timeout(Duration::from_millis(5)));
    let s2 = s.clone();
    let t = std::thread::spawn(move || s2.wait());
    s.close();
    t.join().unwrap();
    assert!(s.is_closed() && s.wait_timeout(Duration::from_millis(1)));
}

#[test]
fn protocols() {
    let p = quorum_consensus::istanbul_protocol();
    assert_eq!(p.name, "istanbul");
    assert_eq!(p.versions, vec![100, 99, 64]);
    assert_eq!(p.lengths[&100], 22);
    assert_eq!(quorum_consensus::eth_protocol(), quorum_consensus::clique_protocol());
    assert_eq!(quorum_consensus::norewards_protocol().lengths[&0], 0);
}
