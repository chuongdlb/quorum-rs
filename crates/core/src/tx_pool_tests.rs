//! Ports of Go `core/tx_list_test.go` and `core/tx_pool_test.go`.

use super::*;
use crate::tx_list::TxList;
use crate::tx_pool::TxPoolConfig;
use quorum_common::{Address, U256};
use quorum_crypto::{generate_key, PrivateKey};
use quorum_types::{sign_tx, HomesteadSigner, Transaction};
use std::sync::Arc;

/// Go `transaction`/`pricedTransaction`.
fn priced_transaction(nonce: u64, gaslimit: u64, gasprice: u64, key: &PrivateKey) -> Arc<Transaction> {
    let tx = Transaction::new_transaction(nonce, Address::default(), U256::from(100u64), gaslimit, U256::from(gasprice), Vec::new());
    Arc::new(sign_tx(&tx, &HomesteadSigner, key).unwrap())
}

fn transaction(nonce: u64, gaslimit: u64, key: &PrivateKey) -> Arc<Transaction> {
    priced_transaction(nonce, gaslimit, 1, key)
}

/// Tests that transactions can be added to strict lists and list contents and nonce boundaries
/// are correctly maintained.
#[test]
fn test_strict_tx_list_add() {
    // Generate a list of transactions to insert
    let key = generate_key();
    let txs: Vec<_> = (0..1024u64).map(|i| transaction(i, 0, &key)).collect();
    // Insert the transactions in a pseudo random order (a stride coprime with 1024)
    let mut list = TxList::new(true);
    for i in 0..txs.len() {
        let v = (i * 389 + 17) % txs.len();
        list.add(txs[v].clone(), TxPoolConfig::default().price_bump);
    }
    // Verify internal state
    assert_eq!(list.txs.items.len(), txs.len(), "transaction count mismatch");
    for (i, tx) in txs.iter().enumerate() {
        let have = &list.txs.items[&tx.nonce()];
        assert!(Arc::ptr_eq(have, tx), "item {i}: transaction mismatch");
    }
}
