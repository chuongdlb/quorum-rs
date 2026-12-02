//! Port of `params/config_test.go` plus JSON round-trip tests.

use super::*;
use quorum_common::{Address, Hash};
use std::sync::Arc;

fn b(v: u64) -> Option<U256> {
    Some(U256::from(v))
}
fn u(v: u64) -> U256 {
    U256::from(v)
}

#[test]
fn max_code_size_and_transaction_size_limit() {
    const CODE_ERR: &str = "Genesis max code size must be between 24 and 128";
    const TX_ERR: &str = "Genesis transaction size limit must be between 32 and 128";
    let code: [(u64, bool); 5] = [(23, false), (24, true), (50, true), (128, true), (129, false)];
    let tx: [(u64, bool); 5] = [(31, false), (32, true), (50, true), (128, true), (129, false)];
    for (size, valid) in code {
        let cfg = ChainConfig { max_code_size: size, transaction_size_limit: 50, ..Default::default() };
        match cfg.is_valid() {
            Ok(()) => assert!(valid, "code size {size}"),
            Err(e) => {
                assert!(!valid, "code size {size}: {e}");
                assert_eq!(e.to_string(), CODE_ERR);
            }
        }
    }
    for (size, valid) in tx {
        let cfg = ChainConfig { max_code_size: 50, transaction_size_limit: size, ..Default::default() };
        match cfg.is_valid() {
            Ok(()) => assert!(valid, "tx size {size}"),
            Err(e) => {
                assert!(!valid, "tx size {size}: {e}");
                assert_eq!(e.to_string(), TX_ERR);
            }
        }
    }
}

fn cce(what: &str, stored: Option<U256>, new: Option<U256>, rewind_to: u64) -> Option<ConfigCompatError> {
    Some(ConfigCompatError { what: what.to_string(), stored_config: stored, new_config: new, rewind_to })
}

#[test]
fn check_compatible() {
    let rec = |blk: u64, size: u64| MaxCodeConfigStruct { block: b(blk), size };
    let (default_rec, rec1, rec2, rec3) = (rec(0, 24), rec(5, 32), rec(10, 40), rec(8, 40));
    let stored0 = vec![default_rec.clone()];
    let stored1 = vec![default_rec.clone(), rec1.clone(), rec2.clone()];
    let stored2 = vec![rec1.clone(), rec2.clone()];
    let valid0 = vec![default_rec.clone(), rec1.clone()];
    let valid1 = vec![default_rec.clone(), rec1.clone(), rec3.clone()];
    let ethash = &*ALL_ETHASH_PROTOCOL_CHANGES;
    let ist = |c: Option<U256>, t: Option<U256>| ChainConfig {
        istanbul: Some(IstanbulConfig { ceil2_nby3_block: c, test_qbft_block: t, ..Default::default() }),
        ..Default::default()
    };

    struct T {
        stored: ChainConfig,
        new: ChainConfig,
        head: u64,
        want: Option<ConfigCompatError>,
    }
    let t = |stored: ChainConfig, new: ChainConfig, head: u64, want: Option<ConfigCompatError>| T { stored, new, head, want };
    let tests = vec![
        t(ethash.clone(), ethash.clone(), 0, None),
        t(ethash.clone(), ethash.clone(), 100, None),
        t(
            ChainConfig { eip150_block: b(10), ..Default::default() },
            ChainConfig { eip150_block: b(20), ..Default::default() },
            9,
            None,
        ),
        t(ethash.clone(), ChainConfig { homestead_block: None, ..Default::default() }, 3, cce("Homestead fork block", b(0), None, 0)),
        t(
            ethash.clone(),
            ChainConfig { homestead_block: b(1), ..Default::default() },
            3,
            cce("Homestead fork block", b(0), b(1), 0),
        ),
        t(
            ChainConfig { homestead_block: b(30), eip150_block: b(10), ..Default::default() },
            ChainConfig { homestead_block: b(25), eip150_block: b(20), ..Default::default() },
            25,
            cce("EIP150 fork block", b(10), b(20), 9),
        ),
        t(
            ChainConfig { constantinople_block: b(30), ..Default::default() },
            ChainConfig { constantinople_block: b(30), petersburg_block: b(30), ..Default::default() },
            40,
            None,
        ),
        t(
            ChainConfig { constantinople_block: b(30), ..Default::default() },
            ChainConfig { constantinople_block: b(30), petersburg_block: b(31), ..Default::default() },
            40,
            cce("Petersburg fork block", None, b(31), 30),
        ),
        t(ist(b(10), None), ist(b(20), None), 4, None),
        t(ist(b(10), None), ist(b(20), None), 30, cce("Ceil 2N/3 fork block", b(10), b(20), 9)),
        t(ist(None, b(50)), ist(None, b(60)), 40, None),
        t(ist(None, b(20)), ist(None, b(30)), 20, cce("Test QBFT fork block", b(20), b(30), 19)),
        t(
            ChainConfig { max_code_size_change_block: b(10), ..Default::default() },
            ChainConfig { max_code_size_change_block: b(20), ..Default::default() },
            30,
            cce("max code size change fork block", b(10), b(20), 9),
        ),
        t(
            ChainConfig { max_code_size_change_block: b(10), ..Default::default() },
            ChainConfig { max_code_size_change_block: b(20), ..Default::default() },
            4,
            None,
        ),
        t(
            ChainConfig { qip714_block: b(10), ..Default::default() },
            ChainConfig { qip714_block: b(20), ..Default::default() },
            30,
            cce("permissions fork block", b(10), b(20), 9),
        ),
        t(
            ChainConfig { qip714_block: b(10), ..Default::default() },
            ChainConfig { qip714_block: b(20), ..Default::default() },
            4,
            None,
        ),
        t(
            ChainConfig { max_code_size_config: stored0.clone(), ..Default::default() },
            ChainConfig::default(),
            4,
            cce("genesis file missing max code size information", b(4), b(4), 3),
        ),
        t(
            ChainConfig { max_code_size_config: stored0.clone(), ..Default::default() },
            ChainConfig { max_code_size_config: stored0.clone(), ..Default::default() },
            4,
            None,
        ),
        t(
            ChainConfig { max_code_size_config: stored0.clone(), ..Default::default() },
            ChainConfig { max_code_size_config: valid0.clone(), ..Default::default() },
            10,
            cce("maxCodeSizeConfig data incompatible. updating maxCodeSize for past", b(10), b(10), 9),
        ),
        t(
            ChainConfig { max_code_size_config: stored0.clone(), ..Default::default() },
            ChainConfig { max_code_size_config: valid0.clone(), ..Default::default() },
            4,
            None,
        ),
        t(
            ChainConfig { max_code_size_config: stored1.clone(), ..Default::default() },
            ChainConfig { max_code_size_config: stored1.clone(), ..Default::default() },
            12,
            None,
        ),
        t(
            ChainConfig { max_code_size_config: stored1.clone(), ..Default::default() },
            ChainConfig { max_code_size_config: valid1.clone(), ..Default::default() },
            12,
            cce("maxCodeSizeConfig data incompatible. maxCodeSize historical data does not match", b(12), b(12), 11),
        ),
        t(
            ChainConfig { max_code_size: 32, ..Default::default() },
            ChainConfig { max_code_size_config: stored2.clone(), ..Default::default() },
            8,
            None,
        ),
        t(
            ChainConfig { max_code_size: 32, ..Default::default() },
            ChainConfig { max_code_size_config: stored2.clone(), ..Default::default() },
            15,
            None,
        ),
        t(
            ChainConfig { max_code_size: 32, max_code_size_change_block: b(10), ..Default::default() },
            ChainConfig { max_code_size_config: stored1.clone(), ..Default::default() },
            15,
            None,
        ),
    ];
    for (i, t) in tests.iter().enumerate() {
        let got = t.stored.check_compatible(&t.new, t.head, false);
        assert_eq!(got, t.want, "case {i}: stored {} new {} head {}", t.stored, t.new, t.head);
    }
}

fn tran(block: Option<U256>, alg: &str, emptyp: Option<u64>) -> Transition {
    Transition {
        block,
        algorithm: alg.to_string(),
        epoch_length: 30000,
        block_period_seconds: 5,
        empty_block_period_seconds: emptyp,
        request_timeout_seconds: 10,
        contract_size_limit: 50,
        ..Default::default()
    }
}

#[test]
fn check_transitions_data() {
    let tran_i0 = tran(b(0), IBFT, None);
    let tran_q5 = tran(b(5), QBFT, Some(10));
    let tran_i10 = tran(b(10), IBFT, None);
    let tran_q8 = tran(b(8), QBFT, Some(10));
    let ibft_tr = vec![tran_i0.clone(), tran_i10.clone()];
    let qbft_tr = vec![tran_q5.clone(), tran_q8.clone()];
    let invalid_transition = vec![tran_i0.clone(), tran_q5.clone(), tran_i10.clone()];
    let invalid_order = vec![tran_q8.clone(), tran_q5.clone()];
    let simple = |blk: u64, f: &dyn Fn(&mut Transition)| {
        let mut t = Transition { block: b(blk), ..Default::default() };
        f(&mut t);
        vec![t]
    };
    let c = |tr: Vec<Transition>| ChainConfig { transitions: tr, ..Default::default() };
    let ok: Vec<(&str, ChainConfig, Option<ConfigError>)> = vec![
        ("mainnet", MAINNET_CHAIN_CONFIG.clone(), None),
        ("ropsten", ROPSTEN_CHAIN_CONFIG.clone(), None),
        ("rinkeby", RINKEBY_CHAIN_CONFIG.clone(), None),
        ("goerli", GOERLI_CHAIN_CONFIG.clone(), None),
        ("yolo", YOLO_V3_CHAIN_CONFIG.clone(), None),
        ("allethash", ALL_ETHASH_PROTOCOL_CHANGES.clone(), None),
        ("allclique", ALL_CLIQUE_PROTOCOL_CHANGES.clone(), None),
        ("test", TEST_CHAIN_CONFIG.clone(), None),
        ("quorum", QUORUM_TEST_CHAIN_CONFIG.clone(), None),
        ("quorummps", QUORUM_MPS_TEST_CHAIN_CONFIG.clone(), None),
        ("ibft", ChainConfig { ibft: Some(IBFTConfig::default()), ..Default::default() }, None),
        ("ibft+tr", ChainConfig { ibft: Some(IBFTConfig::default()), transitions: ibft_tr.clone(), ..Default::default() }, None),
        ("qbft", ChainConfig { qbft: Some(QBFTConfig::default()), ..Default::default() }, None),
        ("qbft+tr", ChainConfig { qbft: Some(QBFTConfig::default()), transitions: qbft_tr.clone(), ..Default::default() }, None),
        ("ibft+qtr", ChainConfig { ibft: Some(IBFTConfig::default()), transitions: qbft_tr.clone(), ..Default::default() }, None),
        ("itr", c(ibft_tr.clone()), None),
        ("qtr", c(qbft_tr.clone()), None),
        (
            "invalidTransition",
            ChainConfig { ibft: Some(IBFTConfig::default()), transitions: invalid_transition, ..Default::default() },
            Some(ConfigError::Transition),
        ),
        (
            "qbft+ibft tr",
            ChainConfig { qbft: Some(QBFTConfig::default()), transitions: ibft_tr.clone(), ..Default::default() },
            Some(ConfigError::Transition),
        ),
        ("order", c(invalid_order), Some(ConfigError::BlockOrder)),
        ("blockmissing", c(vec![tran(None, IBFT, Some(10))]), Some(ConfigError::BlockNumberMissing)),
        ("AA", c(simple(0, &|t| t.algorithm = "AA".into())), Some(ConfigError::TransitionAlgorithm)),
        ("empty alg", c(simple(0, &|t| t.algorithm = "".into())), None),
        (
            "maxcode+size",
            ChainConfig {
                max_code_size_config: vec![MaxCodeConfigStruct { block: b(10), size: 24 }],
                transitions: simple(0, &|t| t.contract_size_limit = 50),
                ..Default::default()
            },
            Some(ConfigError::MaxCodeSizeConfigAndTransitions),
        ),
        ("csl23", c(simple(0, &|t| t.contract_size_limit = 23)), Some(ConfigError::ContractSizeLimit)),
        ("csl129", c(simple(0, &|t| t.contract_size_limit = 129)), Some(ConfigError::ContractSizeLimit)),
        ("csl50", c(simple(0, &|t| t.contract_size_limit = 50)), None),
        ("plain", c(simple(0, &|_| {})), None),
        ("tsl31", c(simple(0, &|t| t.transaction_size_limit = 31)), Some(ConfigError::TransactionSizeLimit)),
        ("tsl129", c(simple(0, &|t| t.transaction_size_limit = 129)), Some(ConfigError::TransactionSizeLimit)),
        ("vsm", c(simple(0, &|t| t.validator_selection_mode = "x".into())), Some(ConfigError::ValidatorSelectionMode)),
        (
            "vca",
            c(simple(0, &|t| t.validator_contract_address = Address([1; 20]))),
            Some(ConfigError::MissingValidatorSelectionMode),
        ),
        ("bm", c(simple(0, &|t| t.beneficiary_mode = Some("bogus".into()))), Some(ConfigError::BeneficiaryMode)),
        (
            "testqbft",
            ChainConfig {
                istanbul: Some(IstanbulConfig { test_qbft_block: b(1), ..Default::default() }),
                transitions: ibft_tr.clone(),
                ..Default::default()
            },
            Some(ConfigError::TestQBFTBlockAndTransitions),
        ),
    ];
    for (name, cfg, want) in ok {
        let got = cfg.check_transitions_data().err();
        assert_eq!(got, want, "{name}");
    }
}

#[test]
fn get_max_code_size() {
    let mut config1 = TEST_CHAIN_CONFIG.clone();
    let mut config2 = TEST_CHAIN_CONFIG.clone();
    let mut config3 = TEST_CHAIN_CONFIG.clone();
    config1.max_code_size_config = vec![MaxCodeConfigStruct { block: b(2), size: 28 }, MaxCodeConfigStruct { block: b(4), size: 32 }];
    config1.max_code_size = 34;
    config2.max_code_size = 36;
    config2.max_code_size_change_block = b(2);
    config3.max_code_size = 0;
    config3.transitions = vec![
        Transition { block: b(2), contract_size_limit: 50, ..Default::default() },
        Transition { block: b(4), contract_size_limit: 54, ..Default::default() },
    ];
    let d = 32 * 1024;
    let tests: Vec<(&ChainConfig, u64, usize)> = vec![
        (&MAINNET_CHAIN_CONFIG, 0, MAX_CODE_SIZE),
        (&ROPSTEN_CHAIN_CONFIG, 0, MAX_CODE_SIZE),
        (&RINKEBY_CHAIN_CONFIG, 0, MAX_CODE_SIZE),
        (&GOERLI_CHAIN_CONFIG, 0, MAX_CODE_SIZE),
        (&YOLO_V3_CHAIN_CONFIG, 0, MAX_CODE_SIZE),
        (&ALL_ETHASH_PROTOCOL_CHANGES, 0, 35 * 1024),
        (&ALL_CLIQUE_PROTOCOL_CHANGES, 0, d),
        (&TEST_CHAIN_CONFIG, 0, d),
        (&QUORUM_TEST_CHAIN_CONFIG, 0, d),
        (&QUORUM_MPS_TEST_CHAIN_CONFIG, 0, d),
        (&config1, 0, MAX_CODE_SIZE),
        (&config1, 1, MAX_CODE_SIZE),
        (&config1, 2, 28 * 1024),
        (&config1, 3, 28 * 1024),
        (&config1, 4, 32 * 1024),
        (&config2, 0, MAX_CODE_SIZE),
        (&config2, 1, MAX_CODE_SIZE),
        (&config2, 2, 36 * 1024),
        (&config2, 3, 36 * 1024),
        (&config3, 0, MAX_CODE_SIZE),
        (&config3, 1, MAX_CODE_SIZE),
        (&config3, 2, 50 * 1024),
        (&config3, 3, 50 * 1024),
        (&config3, 4, 54 * 1024),
        (&config3, 8, 54 * 1024),
    ];
    for (i, (cfg, n, want)) in tests.into_iter().enumerate() {
        assert_eq!(cfg.get_max_code_size(&u(n)), want, "case {i}");
    }
}

fn switch_test(
    set_block: impl Fn(&mut ChainConfig, Option<U256>),
    set_tr: impl Fn(&mut Transition),
    pred: impl Fn(&ChainConfig, &U256) -> bool,
) {
    let mut config1 = TEST_CHAIN_CONFIG.clone();
    let mut config2 = TEST_CHAIN_CONFIG.clone();
    set_block(&mut config1, b(11));
    set_block(&mut config2, None);
    let mut t = Transition { block: b(21), ..Default::default() };
    set_tr(&mut t);
    config2.transitions = vec![t];
    let tests: Vec<(&ChainConfig, u64, bool)> = vec![
        (&MAINNET_CHAIN_CONFIG, 0, false),
        (&config1, 10, false),
        (&config1, 11, true),
        (&config2, 20, false),
        (&config2, 21, true),
        (&config2, 22, true),
    ];
    for (cfg, n, want) in tests {
        assert_eq!(pred(cfg, &u(n)), want, "block {n}");
    }
}

#[test]
fn is_qip714() {
    // TestChainConfig has QIP714Block = 0, so the Go test overrides it explicitly.
    switch_test(
        |c, v| c.qip714_block = v,
        |t| t.enhanced_permissioning_enabled = Some(true),
        |c, n| c.is_qip714(n),
    );
}

#[test]
fn is_privacy_enhancements_enabled() {
    switch_test(
        |c, v| c.privacy_enhancements_block = v,
        |t| t.privacy_enhancements_enabled = Some(true),
        |c, n| c.is_privacy_enhancements_enabled(n),
    );
}

#[test]
fn is_privacy_precompile_enabled() {
    switch_test(
        |c, v| c.privacy_precompile_block = v,
        |t| t.privacy_precompile_enabled = Some(true),
        |c, n| c.is_privacy_precompile_enabled(n),
    );
}

#[test]
fn is_gas_price_enabled() {
    switch_test(
        |c, v| c.enable_gas_price_block = v,
        |t| t.gas_price_enabled = Some(true),
        |c, n| c.is_gas_price_enabled(n),
    );
}

#[test]
fn fork_order() {
    for cfg in [&*MAINNET_CHAIN_CONFIG, &*ROPSTEN_CHAIN_CONFIG, &*RINKEBY_CHAIN_CONFIG, &*GOERLI_CHAIN_CONFIG, &*ALL_ETHASH_PROTOCOL_CHANGES] {
        assert!(cfg.check_config_fork_order().is_ok());
    }
    let c = ChainConfig { homestead_block: b(5), eip150_block: b(3), ..Default::default() };
    assert_eq!(
        c.check_config_fork_order().unwrap_err().to_string(),
        "unsupported fork ordering: homesteadBlock enabled at 5, but eip150Block enabled at 3"
    );
    let c = ChainConfig { eip150_block: b(3), ..Default::default() };
    assert_eq!(
        c.check_config_fork_order().unwrap_err().to_string(),
        "unsupported fork ordering: homesteadBlock not enabled, but eip150Block enabled at 3"
    );
}

#[test]
fn compat_error_display_and_rewind() {
    let e = ConfigCompatError { what: "x".into(), stored_config: None, new_config: b(7), rewind_to: 6 };
    assert_eq!(e.to_string(), "mismatching x in database (have <nil>, want 7, rewindto 6)");
}

#[test]
fn config_string() {
    assert_eq!(
        TEST_CHAIN_CONFIG.to_string(),
        "{ChainID: 10 Homestead: 0 DAO: <nil> DAOSupport: false EIP150: 0 EIP155: 0 EIP158: 0 Byzantium: 0 IsQuorum: false Constantinople: 0 TransactionSizeLimit: 32 MaxCodeSize: 32 Petersburg: 0 Istanbul: 0, Muir Glacier: 0, Berlin: 0  Catalyst: <nil> YOLO v3: <nil> PrivacyEnhancements: <nil> PrivacyPrecompile: <nil> EnableGasPriceBlock: <nil> Engine: ethash}"
    );
}

#[test]
fn trusted_checkpoint_hash() {
    let c = &*MAINNET_TRUSTED_CHECKPOINT;
    assert!(!c.empty());
    assert!(c.hash_equal(&c.hash()));
    assert!(TrustedCheckpoint::default().hash_equal(&Hash::ZERO));
    assert_eq!(TRUSTED_CHECKPOINTS.len(), 4);
    assert_eq!(CHECKPOINT_ORACLES.len(), 4);
}

#[test]
fn json_roundtrip_goquorum_genesis_config() {
    let src = r#"{
        "chainId": 10, "homesteadBlock": 0, "byzantiumBlock": 0, "constantinopleBlock": 0, "petersburgBlock": 0,
        "istanbulBlock": 0, "eip150Block": 0, "eip155Block": 0, "eip158Block": 0,
        "isQuorum": true, "maxCodeSize": 35, "txnSizeLimit": 64,
        "ibft": {"epochlength": 30000, "policy": 0, "ceil2Nby3Block": 0, "blockperiodseconds": 2, "requesttimeoutseconds": 10},
        "qbft": {"epochlength": 30000, "blockReward": "0x12", "validators": [], "maxRequestTimeoutSeconds": 5},
        "transitions": [{"block": 5, "algorithm": "qbft", "2FPlus1Enabled": true, "validators": ["0x0000000000000000000000000000000000000001"]}]
    }"#;
    let cfg: ChainConfig = serde_json::from_str(src).unwrap();
    assert_eq!(cfg.chain_id, b(10));
    assert!(cfg.is_quorum);
    assert_eq!(cfg.ibft.as_ref().unwrap().bft().request_timeout_seconds, 10);
    assert_eq!(cfg.qbft.as_ref().unwrap().block_reward, Some(HexOrDecimal256(u(0x12))));
    assert_eq!(cfg.qbft.as_ref().unwrap().validators, Some(vec![]));
    assert_eq!(cfg.transitions[0].two_f_plus_one(), Some(true));
    let out = serde_json::to_string(&cfg).unwrap();
    let want = r#"{"chainId":10,"homesteadBlock":0,"eip150Block":0,"eip150Hash":"0x0000000000000000000000000000000000000000000000000000000000000000","eip155Block":0,"eip158Block":0,"byzantiumBlock":0,"constantinopleBlock":0,"petersburgBlock":0,"istanbulBlock":0,"ibft":{"epochlength":30000,"blockperiodseconds":2,"requesttimeoutseconds":10,"policy":0,"ceil2Nby3Block":0,"validatorcontractaddress":"0x0000000000000000000000000000000000000000"},"qbft":{"epochlength":30000,"blockperiodseconds":0,"requesttimeoutseconds":0,"policy":0,"validatorcontractaddress":"0x0000000000000000000000000000000000000000","blockReward":"0x12","validators":[],"maxRequestTimeoutSeconds":5},"transitions":[{"block":5,"algorithm":"qbft","validatorcontractaddress":"0x0000000000000000000000000000000000000000","validators":["0x0000000000000000000000000000000000000001"],"2FPlus1Enabled":true}],"isQuorum":true,"txnSizeLimit":64,"maxCodeSize":35,"isMPS":false}"#;
    assert_eq!(out, want);
    let back: ChainConfig = serde_json::from_str(&out).unwrap();
    assert_eq!(back, cfg);
    // The embedded BFTConfig pointer stays nil when no BFT key is present.
    let c: ChainConfig = serde_json::from_str(r#"{"ChainID": 3, "IBFT": {}}"#).unwrap();
    assert_eq!(c.chain_id, b(3));
    assert_eq!(c.ibft, Some(IBFTConfig { bft: None }));
    assert_eq!(serde_json::to_string(&c).unwrap(), r#"{"chainId":3,"eip150Hash":"0x0000000000000000000000000000000000000000000000000000000000000000","ibft":{},"isQuorum":false,"txnSizeLimit":0,"maxCodeSize":0,"isMPS":false}"#);
}

#[test]
fn transitions_pointer_semantics() {
    let src = r#"{"transitions":[{"block":0,"2FPlus1Enabled":true}]}"#;
    let a: ChainConfig = serde_json::from_str(src).unwrap();
    let c: ChainConfig = serde_json::from_str(src).unwrap();
    // separately decoded configs have distinct *bool pointers in Go
    let err = a.check_compatible(&c, 5, false).unwrap();
    assert_eq!(err.what, "transitions.2FPlus1Enabled data incompatible. 2FPlus1Enabled historical data does not match");
    // a struct copy shares the pointer
    assert!(a.check_compatible(&a.clone(), 5, false).is_none());
    let _ = Arc::new(true);
}

#[test]
fn reward_account_and_block_reward() {
    let coinbase = Address([9; 20]);
    let mut cfg = ChainConfig::default();
    assert_eq!(cfg.get_reward_account(&u(1), &coinbase).unwrap(), coinbase);
    cfg.qbft = Some(QBFTConfig { mining_beneficiary: Some(Address([7; 20])), ..Default::default() });
    assert_eq!(cfg.get_reward_account(&u(1), &coinbase).unwrap(), Address([7; 20]));
    cfg.transitions = vec![Transition { block: b(3), beneficiary_mode: Some("validators".into()), ..Default::default() }];
    assert_eq!(cfg.get_reward_account(&u(2), &coinbase).unwrap(), Address([7; 20]));
    assert_eq!(cfg.get_reward_account(&u(3), &coinbase).unwrap(), coinbase);
    cfg.qbft.as_mut().unwrap().beneficiary_mode = Some("bogus".into());
    assert_eq!(
        cfg.get_reward_account(&u(0), &coinbase).unwrap_err().to_string(),
        "BeneficiaryMode must be coinbase|fixed"
    );
    cfg.qbft.as_mut().unwrap().block_reward = Some(HexOrDecimal256(u(5)));
    assert_eq!(cfg.get_block_reward(&u(0)), u(5));
    cfg.transitions[0].block_reward = Some(HexOrDecimal256(u(9)));
    assert_eq!(cfg.get_block_reward(&u(3)), u(9));
}

#[test]
fn hex_or_decimal() {
    assert_eq!(HexOrDecimal256::parse("0x10"), Some(u(16)));
    assert_eq!(HexOrDecimal256::parse("16"), Some(u(16)));
    assert_eq!(HexOrDecimal256::parse(""), Some(U256::ZERO));
    assert_eq!(HexOrDecimal256::parse("zz"), None);
    assert_eq!(serde_json::to_string(&HexOrDecimal256(U256::ZERO)).unwrap(), "\"0x0\"");
}

#[test]
fn rules() {
    let r = TEST_CHAIN_CONFIG.rules(&U256::ZERO);
    assert_eq!(r, *TEST_RULES);
    assert!(r.is_berlin && r.is_istanbul && r.is_petersburg);
    assert_eq!(r.chain_id, u(10));
    let r = ChainConfig { constantinople_block: b(2), ..Default::default() }.rules(&u(3));
    assert!(r.is_petersburg && r.is_constantinople);
}

#[test]
fn bootnodes_and_dns() {
    assert_eq!(MAINNET_BOOTNODES.len(), 8);
    assert_eq!(ROPSTEN_BOOTNODES.len(), 4);
    assert_eq!(known_dns_network(&MAINNET_GENESIS_HASH, "all"), "enrtree://AKA3AM6LPBYEUDMVNU3BSVQJ5AD45Y7YPOHJLEF6W26QOE4VTUDPE@all.mainnet.ethdisco.net");
    assert_eq!(known_dns_network(&Hash::ZERO, "all"), "");
    assert_eq!(dao_drain_list().len(), 116);
    assert_eq!(dao_fork_block_extra(), b"dao-hard-fork".to_vec());
}
