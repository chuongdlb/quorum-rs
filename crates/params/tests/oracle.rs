//! Differential test against the Go `params` package: `tests/data/chainconfig_oracle.json`
//! was produced by `chainconfig_oracle_gen.go.txt` (run against the Go source tree) from
//! `chainconfig_oracle_inputs.json`.

use quorum_common::{Address, U256};
use quorum_params::ChainConfig;
use serde_json::Value;

const BLOCKS: [u64; 14] = [0, 1, 2, 3, 5, 9, 10, 11, 20, 21, 100, 1000, 5_000_000, 10_000_000];

fn errs<T>(r: Result<T, quorum_params::ConfigError>) -> String {
    r.err().map(|e| e.to_string()).unwrap_or_default()
}

#[test]
fn matches_go() {
    let data: Value = serde_json::from_str(include_str!("data/chainconfig_oracle.json")).unwrap();
    let configs = data["configs"].as_array().unwrap();
    let mut decoded: Vec<Option<ChainConfig>> = Vec::new();
    let cb = Address::from_hex_lossy("0x00000000000000000000000000000000000000cb");
    for (i, c) in configs.iter().enumerate() {
        let input = serde_json::to_string(&c["input"]).unwrap();
        let parsed = serde_json::from_str::<ChainConfig>(&input);
        if c.get("decodeErr").is_some() {
            assert!(parsed.is_err(), "case {i}: Go rejects the input but Rust accepted it");
            decoded.push(None);
            continue;
        }
        let cfg = parsed.unwrap_or_else(|e| panic!("case {i}: {e}"));
        assert_eq!(serde_json::to_string(&cfg).unwrap(), c["marshaled"].as_str().unwrap(), "case {i} marshal");
        assert_eq!(cfg.to_string(), c["string"].as_str().unwrap(), "case {i} string");
        let preds = c["preds"].as_object().unwrap();
        for (name, want) in preds {
            let f: Box<dyn Fn(&U256) -> bool> = match name.as_str() {
                "homestead" => Box::new(|n| cfg.is_homestead(n)),
                "dao" => Box::new(|n| cfg.is_dao_fork(n)),
                "eip150" => Box::new(|n| cfg.is_eip150(n)),
                "eip155" => Box::new(|n| cfg.is_eip155(n)),
                "eip158" => Box::new(|n| cfg.is_eip158(n)),
                "byzantium" => Box::new(|n| cfg.is_byzantium(n)),
                "constantinople" => Box::new(|n| cfg.is_constantinople(n)),
                "petersburg" => Box::new(|n| cfg.is_petersburg(n)),
                "istanbul" => Box::new(|n| cfg.is_istanbul(n)),
                "muir" => Box::new(|n| cfg.is_muir_glacier(n)),
                "berlin" => Box::new(|n| cfg.is_berlin(n)),
                "catalyst" => Box::new(|n| cfg.is_catalyst(n)),
                "ewasm" => Box::new(|n| cfg.is_ewasm(n)),
                "qip714" => Box::new(|n| cfg.is_qip714(n)),
                "privEnh" => Box::new(|n| cfg.is_privacy_enhancements_enabled(n)),
                "privPre" => Box::new(|n| cfg.is_privacy_precompile_enabled(n)),
                "gasPrice" => Box::new(|n| cfg.is_gas_price_enabled(n)),
                other => panic!("unknown predicate {other}"),
            };
            for (k, b) in BLOCKS.iter().enumerate() {
                assert_eq!(f(&U256::from(*b)), want[k].as_bool().unwrap(), "case {i} {name} at {b}");
            }
        }
        for (k, b) in BLOCKS.iter().enumerate() {
            let n = U256::from(*b);
            assert_eq!(cfg.get_max_code_size(&n) as u64, c["maxCode"][k].as_u64().unwrap(), "case {i} maxcode at {b}");
            assert_eq!(cfg.get_transaction_size_limit(&n), c["txLimit"][k].as_u64().unwrap(), "case {i} txlimit at {b}");
            assert_eq!(cfg.get_miner_min_gas_limit(&n, 77), c["minGas"][k].as_u64().unwrap(), "case {i} mingas at {b}");
            let got = match cfg.get_reward_account(&n, &cb) {
                Ok(a) => format!("{a}||{}", cfg.get_block_reward(&n)),
                Err(e) => format!("{}|{e}|{}", Address::ZERO, cfg.get_block_reward(&n)),
            };
            assert_eq!(got, c["reward"][k].as_str().unwrap(), "case {i} reward at {b}");
        }
        assert_eq!(errs(cfg.is_valid()), c["isValid"].as_str().unwrap(), "case {i} is_valid");
        assert_eq!(errs(cfg.check_max_code_config_data()), c["checkMax"].as_str().unwrap(), "case {i} check_max");
        assert_eq!(errs(cfg.check_transitions_data()), c["checkTr"].as_str().unwrap(), "case {i} check_tr");
        assert_eq!(errs(cfg.check_config_fork_order()), c["forkOrder"].as_str().unwrap(), "case {i} fork order");
        decoded.push(Some(cfg));
    }

    let nil = |v: &Option<U256>| v.map(|x| x.to_string()).unwrap_or_else(|| "<nil>".into());
    let mut n = 0;
    for line in data["compat"].as_array().unwrap() {
        let line = line.as_str().unwrap();
        let p: Vec<&str> = line.splitn(5, '|').collect();
        let (a, b): (usize, usize) = (p[0].parse().unwrap(), p[1].parse().unwrap());
        let (head, q): (u64, bool) = (p[2].parse().unwrap(), p[3] == "true");
        let got = decoded[a].as_ref().unwrap().check_compatible(decoded[b].as_ref().unwrap(), head, q);
        let got = match got {
            None => String::new(),
            Some(e) => format!("{}|{}|{}|{}|{}", e, e.what, nil(&e.stored_config), nil(&e.new_config), e.rewind_to),
        };
        assert_eq!(got, p[4], "compat {a} vs {b} at head {head} q={q}");
        n += 1;
    }
    assert!(n > 4000, "{n}");
}
