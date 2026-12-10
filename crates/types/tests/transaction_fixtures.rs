//! Runs the ethereum/tests `TransactionTests` fixtures through the transaction decoder and
//! the signers, as Go's `tests/transaction_test.go` + `transaction_test_util.go` do.
//!
//! The fixture directory is `$ETHEREUM_TESTS_DIR/TransactionTests` (default
//! `/Users/henry/source/quorum-rs-toolchain/ethereum-tests`). The Go test's skip list is
//! reproduced exactly; the skipped files are still run and reported (not asserted).

use quorum_common::{Address, U256};
use quorum_params::*;
use quorum_types::*;
use serde_json::Value;
use std::path::{Path, PathBuf};

fn fixtures_dir() -> PathBuf {
    let base = std::env::var("ETHEREUM_TESTS_DIR").unwrap_or_else(|_| "/Users/henry/source/quorum-rs-toolchain/ethereum-tests".to_string());
    PathBuf::from(base).join("TransactionTests")
}

/// Go `core.IntrinsicGas` (with its `ErrGasUintOverflow`).
fn intrinsic_gas(data: &[u8], access_list: &AccessList, is_contract_creation: bool, is_homestead: bool, is_eip2028: bool) -> std::result::Result<u64, String> {
    let mut gas: u64 = if is_contract_creation && is_homestead { TX_GAS_CONTRACT_CREATION } else { TX_GAS };
    if !data.is_empty() {
        let nz = data.iter().filter(|b| **b != 0).count() as u64;
        let non_zero_gas = if is_eip2028 { TX_DATA_NON_ZERO_GAS_EIP2028 } else { TX_DATA_NON_ZERO_GAS_FRONTIER };
        if (u64::MAX - gas) / non_zero_gas < nz {
            return Err("gas uint64 overflow".into());
        }
        gas += nz * non_zero_gas;
        let z = data.len() as u64 - nz;
        if (u64::MAX - gas) / TX_DATA_ZERO_GAS < z {
            return Err("gas uint64 overflow".into());
        }
        gas += z * TX_DATA_ZERO_GAS;
    }
    gas += access_list.len() as u64 * TX_ACCESS_LIST_ADDRESS_GAS;
    gas += access_list.storage_keys() as u64 * TX_ACCESS_LIST_STORAGE_KEY_GAS;
    Ok(gas)
}

fn validate_tx(rlp_data: &[u8], signer: &dyn Signer, is_homestead: bool, is_istanbul: bool) -> std::result::Result<(Address, quorum_common::Hash), String> {
    let tx: Transaction = quorum_rlp::decode(rlp_data).map_err(|e| e.to_string())?;
    let sender = sender(signer, &tx).map_err(|e| e.to_string())?;
    // Intrinsic gas
    let required = intrinsic_gas(tx.data(), &tx.access_list(), tx.to().is_none(), is_homestead, is_istanbul)?;
    if required > tx.gas() {
        return Err(format!("insufficient gas ( {} < {} )", tx.gas(), required));
    }
    Ok((sender, tx.hash()))
}

/// Go `TransactionTest.Run`.
fn run_test(test: &Value, chain_id: Option<U256>) -> std::result::Result<(), String> {
    let get = |obj: &Value, key: &str| -> Option<Value> {
        obj.as_object()?.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v.clone())
    };
    let rlp_hex = get(test, "rlp").and_then(|v| v.as_str().map(str::to_string)).ok_or("missing rlp")?;
    let rlp_data = quorum_common::hexutil::decode(&rlp_hex).map_err(|e| e.to_string())?;

    let frontier = FrontierSigner;
    let homestead = HomesteadSigner;
    let eip155 = EIP155Signer::new(chain_id);
    let cases: [(&str, &dyn Signer, bool, bool); 7] = [
        ("Frontier", &frontier, false, false),
        ("Homestead", &homestead, true, false),
        ("EIP150", &homestead, true, false),
        ("EIP158", &eip155, true, false),
        ("Byzantium", &eip155, true, false),
        ("Constantinople", &eip155, true, false),
        ("Istanbul", &eip155, true, true),
    ];
    for (name, signer, is_homestead, is_istanbul) in cases {
        let res = validate_tx(&rlp_data, signer, is_homestead, is_istanbul);
        let fork = get(test, name);
        let want_sender = fork.as_ref().and_then(|f| get(f, "sender")).and_then(|v| v.as_str().map(str::to_string)).filter(|s| !s.is_empty());
        let want_hash = fork.as_ref().and_then(|f| get(f, "hash")).and_then(|v| v.as_str().map(str::to_string)).filter(|s| !s.is_empty());
        // Go compares the sender against the zero value of `common.UnprefixedAddress`.
        let want_sender = want_sender.map(|s| Address::from_hex_lossy(&s)).filter(|a| *a != Address::ZERO);
        let Some(want_sender) = want_sender else {
            if let Ok((sender, _)) = res {
                return Err(format!("expected error, got none (address {sender:?})[{name}]"));
            }
            continue;
        };
        let (sender, hash) = res.map_err(|e| format!("got error, expected none: {e}"))?;
        if sender != want_sender {
            return Err(format!("sender mismatch: got {sender:?}, want {want_sender:?}"));
        }
        let want_hash = quorum_common::Hash::from_hex_lossy(&want_hash.unwrap_or_default());
        if hash != want_hash {
            return Err(format!("hash mismatch: got {hash:?}, want {want_hash:?}"));
        }
    }
    Ok(())
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            walk(&p, out);
        } else if p.extension().map_or(false, |e| e == "json") {
            out.push(p);
        }
    }
}

/// The Go `skipLoad` patterns (`^...` anchored on the path relative to the directory).
fn go_skipped(rel: &str) -> bool {
    rel.starts_with("ttWrongRLP/")
        || rel == "ttGasLimit/TransactionWithGasLimitxPriceOverflow.json"
        // Quorum: V = 37/38 transactions select the private signer
        || rel == "ttGasLimit/TransactionWithHihghGasLimit63m1.json"
        || rel == "ttVValue/V_equals38.json"
        || rel == "ttVValue/V_equals37.json"
        || (rel.starts_with("ttSignature/Vitalik_") && {
            let n = rel.trim_start_matches("ttSignature/Vitalik_").trim_end_matches(".json");
            n.parse::<u32>().map_or(false, |n| (1..=11).contains(&n))
        })
        || rel.contains("TransactionWithGasPriceOverflow")
        || rel == "ttNonce/TransactionWithHighNonce256.json"
        || rel == "ttValue/TransactionWithHighValueOverflow.json"
}

#[test]
fn ethereum_transaction_tests() {
    let dir = fixtures_dir();
    assert!(dir.is_dir(), "fixtures not found at {dir:?} (set ETHEREUM_TESTS_DIR)");
    let mut files = Vec::new();
    walk(&dir, &mut files);

    let chain_id = MAINNET_CHAIN_CONFIG.chain_id;
    let (mut run, mut passed, mut skipped, mut skipped_would_pass) = (0, 0, 0, 0);
    let mut failures = Vec::new();
    let mut skipped_report = Vec::new();
    for f in &files {
        let rel = f.strip_prefix(&dir).unwrap().to_string_lossy().to_string();
        let content = std::fs::read_to_string(f).unwrap();
        let v: Value = match serde_json::from_str(&content) {
            Ok(v) => v,
            Err(e) => {
                // ttWrongRLP files hold invalid JSON hex for Go's loader too
                assert!(go_skipped(&rel), "{rel}: unparsable fixture: {e}");
                skipped += 1;
                skipped_report.push(format!("{rel}: unparsable ({e})"));
                continue;
            }
        };
        for (name, test) in v.as_object().unwrap() {
            let res = run_test(test, chain_id);
            if go_skipped(&rel) {
                skipped += 1;
                if res.is_ok() {
                    skipped_would_pass += 1;
                }
                skipped_report.push(format!("{rel}/{name}: {}", res.map_or_else(|e| format!("fails ({e})"), |_| "passes".into())));
                continue;
            }
            run += 1;
            match res {
                Ok(()) => passed += 1,
                Err(e) => failures.push(format!("{rel}/{name}: {e}")),
            }
        }
    }
    println!("TransactionTests: files={} run={run} passed={passed} failed={} go-skipped={skipped} (of which pass anyway: {skipped_would_pass})", files.len(), failures.len());
    for s in &skipped_report {
        println!("  skipped by Go: {s}");
    }
    assert!(failures.is_empty(), "{} fixture failures:\n{}", failures.len(), failures.join("\n"));
    assert!(run > 90, "suspiciously few fixtures ran: {run}");
}
