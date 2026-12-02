//! Port of `tests/transaction_test_util.go`: RLP decoding and sender derivation of
//! transactions (the `TransactionTests` of ethereum/tests).

use quorum_common::{Address, Hash, U256};
use quorum_core::state_transition::intrinsic_gas;
use quorum_types::{sender, EIP155Signer, FrontierSigner, HomesteadSigner, Signer, Transaction};
use serde_json::Value;

fn validate_tx(rlp_data: &[u8], signer: &dyn Signer, is_homestead: bool, is_istanbul: bool) -> Result<(Address, Hash), String> {
    let tx: Transaction = quorum_rlp::decode(rlp_data).map_err(|e| e.to_string())?;
    let sender = sender(signer, &tx).map_err(|e| e.to_string())?;
    // Intrinsic gas
    let required = intrinsic_gas(tx.data(), &tx.access_list(), tx.to().is_none(), is_homestead, is_istanbul).map_err(|e| e.to_string())?;
    if required > tx.gas() {
        return Err(format!("insufficient gas ( {} < {} )", tx.gas(), required));
    }
    Ok((sender, tx.hash()))
}

fn get<'a>(obj: &'a Value, key: &str) -> Option<&'a Value> {
    obj.as_object()?.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v)
}

/// `(*TransactionTest).Run`
pub fn run(test: &Value, chain_id: Option<U256>) -> Result<(), String> {
    let rlp_hex = get(test, "rlp").and_then(|v| v.as_str()).ok_or("missing rlp")?;
    let rlp_data = quorum_common::hexutil::decode(rlp_hex).map_err(|e| e.to_string())?;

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
        let want_sender = fork.and_then(|f| get(f, "sender")).and_then(|v| v.as_str()).filter(|s| !s.is_empty());
        let want_hash = fork.and_then(|f| get(f, "hash")).and_then(|v| v.as_str()).filter(|s| !s.is_empty());
        // Go compares the sender against the zero value of `common.UnprefixedAddress`.
        let want_sender = want_sender.map(Address::from_hex_lossy).filter(|a| *a != Address::ZERO);
        let Some(want_sender) = want_sender else {
            if let Ok((sender, _)) = res {
                return Err(format!("expected error, got none (address {})[{name}]", sender.checksum_hex()));
            }
            continue;
        };
        let (sender, hash) = res.map_err(|e| format!("got error, expected none: {e}"))?;
        if sender != want_sender {
            return Err(format!("sender mismatch: got {}, want {}", hex::encode(sender.0), hex::encode(want_sender.0)));
        }
        let want_hash = Hash::from_hex_lossy(want_hash.unwrap_or_default());
        if hash != want_hash {
            return Err(format!("hash mismatch: got {}, want {}", hex::encode(hash.0), hex::encode(want_hash.0)));
        }
    }
    Ok(())
}
