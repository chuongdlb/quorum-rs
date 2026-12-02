//! `state_set_utilities_test.go`, `state_fetcher_test.go` and the log handling tests of
//! `state_setter_test.go`.

use std::collections::HashMap;
use std::sync::Arc;

use quorum_common::{Address, EncryptedPayloadHash, Hash, U256};
use quorum_ethdb::rawdb;
use quorum_private::engine::PtmError;
use quorum_state::{PrivacyMetadata, StateDatabase, StateDb};
use quorum_types::{Log, PrivateStateIdentifier, PRIVACY_FLAG_PARTY_PROTECTION};

use super::mocks::MockPtm;
use crate::privacy_extension::*;
use crate::state_fetcher::address_state_as_json;

pub const INPUT: &str = r#"{"0x2222222222222222222222222222222222222222":
				{"state":
					{"balance":"22",
						"nonce":5,
						"root":"56e81f171bcc55a6ff8345e692c0f86e5b48e01b996cadc001622fb5e363b421",
						"codeHash":"87874902497a5bb968da31a2998d8f22e949d1ef6214bcdedd8bae24cca4b9e3",
						"code":"03030303030303",
						"storage":{
							"0x56e81f171bcc55a6ff8345e692c0f86e5b48e01b996cadc001622fb5e363b421": "2a"
						}
				}}}"#;

pub fn new_statedb() -> StateDb {
    StateDb::new(Hash::ZERO, StateDatabase::new(rawdb::new_memory_database())).unwrap()
}

pub fn addr2() -> Address {
    Address::from_hex("0x2222222222222222222222222222222222222222")
}

pub fn create_statedb(metadata: &PrivacyMetadata) -> StateDb {
    let statedb = new_statedb();
    let accounts = parse_account_dump(INPUT.as_bytes()).expect("error when unmarshalling static data");
    assert!(set_state(&statedb, &accounts, metadata, None), "unexpected error when setting state");
    statedb
}

fn topic_log(topics: Vec<Hash>) -> Log {
    Log { topics, ..Default::default() }
}

#[test]
fn log_contains_extension_topic_with_wrong_length_returns_false() {
    assert!(!log_contains_extension_topic(&topic_log(vec![Hash::ZERO, Hash::ZERO])));
}

#[test]
fn log_contains_extension_topic_with_wrong_hash_returns_false() {
    let l = topic_log(vec![Hash::from_hex("0xf20540914db019dd7c8d05ed165316a58d1583642772ac46f3d0c29b8644bd36")]);
    assert!(!log_contains_extension_topic(&l));
}

#[test]
fn log_contains_extension_topic_with_correct_hash_returns_true() {
    let l = topic_log(vec![Hash::from_hex("0x67a92539f3cbd7c5a9b36c23c0e2beceb27d2e1b3cd8eda02c623689267ae71e")]);
    assert!(log_contains_extension_topic(&l));
}

#[test]
fn state_set_with_listed_accounts() {
    let statedb = create_statedb(&PrivacyMetadata::default());
    let address = addr2();

    // we don't save PrivacyMetadata if it's standardprivate
    assert!(statedb.get_privacy_metadata(&address).is_err());

    assert_eq!(statedb.get_balance(&address), U256::from(22u64));
    assert_eq!(statedb.get_code(&address).as_slice(), &[3u8, 3, 3, 3, 3, 3, 3]);
    assert_eq!(statedb.get_nonce(&address), 5);
    let storage = statedb.get_storage_root(&address).unwrap();
    assert_eq!(storage, Hash::from_hex("0x56e81f171bcc55a6ff8345e692c0f86e5b48e01b996cadc001622fb5e363b421"));
    let key = Hash::from_hex("0x56e81f171bcc55a6ff8345e692c0f86e5b48e01b996cadc001622fb5e363b421");
    assert_eq!(statedb.get_state(&address, &key), Hash::from_hex("0x2a"));
}

#[test]
fn state_set_with_listed_accounts_fails_on_invalid_balance() {
    let input = r#"{"0x2222222222222222222222222222222222222222":{"state":{"balance":"invalid","nonce":5,"root":"56e81f171bcc55a6ff8345e692c0f86e5b48e01b996cadc001622fb5e363b421","codeHash":"87874902497a5bb968da31a2998d8f22e949d1ef6214bcdedd8bae24cca4b9e3","code":"03030303030303","storage":{}}}}"#;
    let statedb = new_statedb();
    let accounts = parse_account_dump(input.as_bytes()).unwrap();
    assert!(!set_state(&statedb, &accounts, &PrivacyMetadata::default(), None));
}

#[test]
fn set_privacy_metadata_updates_only_when_not_standard_private() {
    let statedb = create_statedb(&PrivacyMetadata::default());
    let address = addr2();

    let hash = EncryptedPayloadHash::from_bytes(&[10]);
    set_privacy_metadata(&statedb, &address, &quorum_common::base64::encode_std(&[10]));
    // we don't save PrivacyMetadata if it's standardprivate
    assert!(statedb.get_privacy_metadata(&address).is_err());

    statedb.set_privacy_metadata(&address, Some(PrivacyMetadata { creation_tx_hash: hash, privacy_flag: PRIVACY_FLAG_PARTY_PROTECTION }));
    let pm = statedb.get_privacy_metadata(&address).unwrap().unwrap();
    assert_eq!(pm.privacy_flag, PRIVACY_FLAG_PARTY_PROTECTION);
    assert_eq!(pm.creation_tx_hash, hash);

    let new_hash = EncryptedPayloadHash::from_bytes(&[20]);
    set_privacy_metadata(&statedb, &address, &quorum_common::base64::encode_std(&[20]));
    let pm = statedb.get_privacy_metadata(&address).unwrap().unwrap();
    assert_eq!(pm.privacy_flag, PRIVACY_FLAG_PARTY_PROTECTION);
    assert_eq!(pm.creation_tx_hash, new_hash);
}

#[test]
fn set_state_with_managed_parties() {
    let statedb = create_statedb(&PrivacyMetadata::default());
    let address = addr2();
    let preset = vec!["mp1".to_string(), "mp2".to_string()];
    statedb.set_managed_parties(&address, preset.clone());
    assert_eq!(statedb.get_managed_parties(&address).unwrap(), preset);

    let extra = vec!["mp1".to_string(), "mp2".to_string(), "mp3".to_string()];
    let accounts = parse_account_dump(INPUT.as_bytes()).unwrap();
    assert!(set_state(&statedb, &accounts, &PrivacyMetadata::default(), Some(&extra)));
    assert_eq!(statedb.get_managed_parties(&address).unwrap(), extra);
}

fn accounts_for(addrs: &[&str]) -> HashMap<String, AccountWithMetadata> {
    addrs.iter().map(|a| (a.to_string(), AccountWithMetadata::default())).collect()
}

#[test]
fn validate_accounts_exist_all_present() {
    let expected = [Address::from_hex("0x2222222222222222222222222222222222222222"), Address::from_hex("0x3333333333333333333333333333333333333333")];
    let actual = accounts_for(&["0x2222222222222222222222222222222222222222", "0x3333333333333333333333333333333333333333"]);
    assert!(validate_accounts_exist(&expected, &actual));
}

#[test]
fn validate_accounts_exist_not_all_present() {
    let expected = [Address::from_hex("0x2222222222222222222222222222222222222222"), Address::from_hex("0x3333333333333333333333333333333333333333")];
    let actual = accounts_for(&["0x2222222222222222222222222222222222222222", "0x4444444444444444444444444444444444444444"]);
    assert!(!validate_accounts_exist(&expected, &actual));
}

/// The key of the map is compared with the checksummed address (`account.String()`).
#[test]
fn validate_accounts_exist_uses_the_checksummed_key() {
    let a = Address::from_hex("0x5aaeb6053f3e94c9b9a09f33669435e7ef1beaed");
    assert!(validate_accounts_exist(&[a], &accounts_for(&["0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed"])));
    assert!(!validate_accounts_exist(&[a], &accounts_for(&["0x5aaeb6053f3e94c9b9a09f33669435e7ef1beaed"])));
}

#[test]
fn set_managed_parties_merges_without_duplicates() {
    let statedb = create_statedb(&PrivacyMetadata::default());
    let address = addr2();
    statedb.set_managed_parties(&address, vec!["mp1".into(), "mp2".into()]);

    let ptm = MockPtm::new().with_receive(Ok((String::new(), vec!["mp1".into(), "mp3".into()], None, None)));
    let mut h = [0u8; 64];
    h[0] = 86;
    let ptm_hash = EncryptedPayloadHash::from_bytes(&h).to_base64();
    set_managed_parties(&*ptm, &statedb, &address, &ptm_hash);

    let mp = statedb.get_managed_parties(&address).unwrap();
    assert_eq!(mp.len(), 3);
    for m in ["mp1", "mp2", "mp3"] {
        assert!(mp.iter().any(|x| x == m), "{m} missing from {mp:?}");
    }
}

#[test]
fn set_managed_parties_invalid_hash_changes_nothing() {
    let statedb = create_statedb(&PrivacyMetadata::default());
    let address = addr2();
    let preset = vec!["mp1".to_string(), "mp2".to_string()];
    statedb.set_managed_parties(&address, preset.clone());

    let ptm = MockPtm::new().with_receive(Ok((String::new(), vec!["mp1".into(), "mp3".into()], None, None)));
    let mut h = [0u8; 64];
    h[0] = 86;
    // should be base64, so hex will fail
    let hex_hash = EncryptedPayloadHash::from_bytes(&h).hex();
    set_managed_parties(&*ptm, &statedb, &address, &hex_hash);
    assert_eq!(statedb.get_managed_parties(&address).unwrap(), preset);
}

/// `TestDumpAddressWhenFound`
#[test]
fn dump_address_when_found() {
    let statedb = new_statedb();
    let address = addr2();
    statedb.set_balance(&address, &U256::from(22u64));
    statedb.set_code(&address, vec![3, 3, 3, 3, 3, 3, 3]);
    statedb.commit(false).unwrap();

    let out = address_state_as_json(&statedb, &address).unwrap();
    let want = r#"{"0x2222222222222222222222222222222222222222":{"state":{"balance":"22","nonce":0,"root":"56e81f171bcc55a6ff8345e692c0f86e5b48e01b996cadc001622fb5e363b421","codeHash":"87874902497a5bb968da31a2998d8f22e949d1ef6214bcdedd8bae24cca4b9e3","code":"03030303030303"}}}"#;
    assert_eq!(String::from_utf8(out).unwrap(), want);
}

/// `TestDumpAddressWhenNotFound`
#[test]
fn dump_address_when_not_found() {
    let statedb = new_statedb();
    statedb.commit(false).unwrap();
    assert!(address_state_as_json(&statedb, &addr2()).is_err());
}

fn no_extension_changes(logs: &[Log]) {
    let ptm: Arc<MockPtm> = MockPtm::new();
    let handler = ExtensionHandler::new(ptm);
    let statedb = create_statedb(&PrivacyMetadata::default());
    let db_before = statedb.copy();
    let root_before = statedb.commit(true).unwrap();

    handler.check_extension_and_set_private_state(logs, &statedb, &PrivateStateIdentifier::default_psi());

    assert_eq!(statedb.commit(true).unwrap(), root_before);
    let a = addr2();
    assert_eq!(db_before.get_managed_parties(&a).unwrap(), statedb.get_managed_parties(&a).unwrap());
    assert_eq!(db_before.get_privacy_metadata(&a).ok(), statedb.get_privacy_metadata(&a).ok());
}

#[test]
fn check_extension_and_set_private_state_no_logs() {
    no_extension_changes(&[]);
}

#[test]
fn check_extension_and_set_private_state_logs_are_not_extension_logs() {
    let l = Log {
        address: Address::from_hex("0x9ccd1e1089c79fe1cca81601fc9ccfa24f77eb58"),
        topics: vec![Hash::from_hex("0x24ec1d3ff24c2f6ff210738839dbc339cd45a5294d85c79361016243157aae7b")],
        data: vec![],
        block_number: 6,
        tx_hash: Hash::from_hex("0x5faf9ffe6fedc1139bdc1af20b26a2e113d16d736be872571458f8d4bcc048c7"),
        tx_index: 0,
        block_hash: Hash::from_hex("0x7e7fb6985ff7e1c7293b8e3202a2b101458acd0b93b5fbed18aab40e8cbeb587"),
        index: 0,
        removed: false,
        ..Default::default()
    };
    no_extension_changes(&[l]);
}

#[allow(dead_code)]
fn unused(_: PtmError) {}

/// Go parses the balance with `big.Int.SetString`, which accepts a negative number and a number
/// of any size; committing such a state panics there (rlp cannot encode it). The Rust setter
/// rejects them like any other invalid balance and reverts.
#[test]
fn negative_or_oversized_balance_is_rejected() {
    for bal in ["-5", "115792089237316195423570985008687907853269984665640564039457584007913129639936", "", " 5", "5 ", "0x5", "1_0"] {
        let statedb = new_statedb();
        let input = format!(r#"{{"0x2222222222222222222222222222222222222222":{{"state":{{"balance":"{bal}","nonce":5,"code":"03"}}}}}}"#);
        let accounts = parse_account_dump(input.as_bytes()).unwrap();
        assert!(!set_state(&statedb, &accounts, &PrivacyMetadata::default(), None), "balance {bal:?}");
    }
    for (bal, want) in [("0", 0u64), ("+7", 7), ("007", 7)] {
        let statedb = new_statedb();
        let input = format!(r#"{{"0x2222222222222222222222222222222222222222":{{"state":{{"balance":"{bal}"}}}}}}"#);
        let accounts = parse_account_dump(input.as_bytes()).unwrap();
        assert!(set_state(&statedb, &accounts, &PrivacyMetadata::default(), None), "balance {bal:?}");
        assert_eq!(statedb.get_balance(&addr2()), U256::from(want));
    }
}
