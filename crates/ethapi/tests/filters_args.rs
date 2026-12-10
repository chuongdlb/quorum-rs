use quorum_common::{Address, Hash};
use quorum_ethapi::filters::{bloom_filter, filter_logs, FilterCriteria};
use quorum_rpc::RpcArg;
use quorum_types::{Bloom, Log, PrivateStateIdentifier};

fn crit(s: &str) -> Result<FilterCriteria, String> {
    FilterCriteria::decode(s.as_bytes())
}

#[test]
fn filter_criteria_decoding_like_go() {
    let a = "0x00000000000000000000000000000000000000aa";
    let t = format!("0x{}", "11".repeat(32));
    let c = crit(&format!(r#"{{"fromBlock":"0x5","toBlock":"latest","address":"{a}","topics":[null,"{t}",["{t}",null]]}}"#)).unwrap();
    assert_eq!(c.from_block, Some(5));
    assert_eq!(c.to_block, Some(-1));
    assert_eq!(c.addresses.len(), 1);
    assert_eq!(c.topics.len(), 3);
    assert!(c.topics[0].is_empty(), "null topic is a wildcard");
    assert_eq!(c.topics[1].len(), 1);
    assert!(c.topics[2].is_empty(), "a null inside the list makes the position a wildcard");

    let c = crit(&format!(r#"{{"address":["{a}","{a}"]}}"#)).unwrap();
    assert_eq!(c.addresses.len(), 2);
    let c = crit("{}").unwrap();
    assert!(c.addresses.is_empty() && c.topics.is_empty() && c.from_block.is_none());

    assert_eq!(crit(&format!(r#"{{"blockHash":"{t}","fromBlock":"0x1"}}"#)).unwrap_err(), "cannot specify both BlockHash and FromBlock/ToBlock, choose one or the other");
    assert_eq!(crit(r#"{"address":"0x12"}"#).unwrap_err(), "invalid address: hex has invalid length 1 after decoding; expected 20 for address");
    assert_eq!(crit(r#"{"address":[1]}"#).unwrap_err(), "non-string address at index 0");
    assert_eq!(crit(r#"{"address":5}"#).unwrap_err(), "invalid addresses in query");
    assert_eq!(crit(r#"{"topics":[5]}"#).unwrap_err(), "invalid topic(s)");
    assert_eq!(crit(r#"{"topics":["0x12"]}"#).unwrap_err(), "hex has invalid length 1 after decoding; expected 32 for topic");
}

fn log(addr: u8, topics: &[u8], block: u64, psi: &str) -> Log {
    Log { address: Address::from_slice(&[addr; 20]), topics: topics.iter().map(|b| Hash::from_slice(&[*b; 32])).collect(), block_number: block, psi: PrivateStateIdentifier(psi.into()), ..Default::default() }
}

#[test]
fn log_matching() {
    let logs = vec![log(1, &[7, 8], 3, ""), log(2, &[7], 4, ""), log(1, &[9, 9], 5, "")];
    let h = |b: u8| Hash::from_slice(&[b; 32]);
    let psi = PrivateStateIdentifier("private".into());
    // address filter
    assert_eq!(filter_logs(&logs, None, None, &[Address::from_slice(&[1; 20])], &[], &psi).len(), 2);
    // topic positions: [[7]] matches the first two; [[7],[8]] only the first; more filter topics than log topics is no match
    assert_eq!(filter_logs(&logs, None, None, &[], &[vec![h(7)]], &psi).len(), 2);
    assert_eq!(filter_logs(&logs, None, None, &[], &[vec![h(7)], vec![h(8)]], &psi).len(), 1);
    assert_eq!(filter_logs(&logs, None, None, &[], &[vec![], vec![], vec![]], &psi).len(), 0);
    // block range
    assert_eq!(filter_logs(&logs, Some(4), Some(4), &[], &[], &psi).len(), 1);
    assert_eq!(filter_logs(&logs, Some(-1), Some(-1), &[], &[], &psi).len(), 3, "negative bounds are not applied");
    // a private-state log is only visible to its own PSI
    let priv_logs = vec![log(1, &[7], 3, "PS1"), log(1, &[7], 3, "")];
    assert_eq!(filter_logs(&priv_logs, None, None, &[], &[], &PrivateStateIdentifier("PS1".into())).len(), 2);
    assert_eq!(filter_logs(&priv_logs, None, None, &[], &[], &PrivateStateIdentifier("PS2".into())).len(), 1);
}

#[test]
fn bloom_matching() {
    let mut b = Bloom::default();
    let a = Address::from_slice(&[1; 20]);
    b.add(a.as_ref());
    let t = Hash::from_slice(&[7; 32]);
    b.add(t.as_ref());
    assert!(bloom_filter(&b, &[a], &[vec![t]]));
    assert!(bloom_filter(&b, &[], &[]));
    assert!(!bloom_filter(&b, &[Address::from_slice(&[2; 20])], &[]));
    assert!(!bloom_filter(&b, &[a], &[vec![Hash::from_slice(&[8; 32])]]));
    assert!(bloom_filter(&b, &[a], &[vec![]]), "empty rule set is a wildcard");
}
