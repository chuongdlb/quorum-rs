//! Port of `receipt_test.go`.

use crate::*;
use quorum_common::{Address, Hash, U256};
use quorum_params::{QUORUM_MPS_TEST_CHAIN_CONFIG, TEST_CHAIN_CONFIG};
use std::collections::BTreeMap;
use std::sync::Arc;

fn u(v: u64) -> U256 {
    U256::from(v)
}
fn h(s: &str) -> Hash {
    Hash::from_hex_lossy(s)
}
fn a(b: &[u8]) -> Address {
    Address::from_slice(b)
}
fn psi(s: &str) -> PrivateStateIdentifier {
    PrivateStateIdentifier::from(s)
}

fn log(addr: &[u8], topics: bool) -> Log {
    Log {
        address: a(addr),
        topics: if topics { vec![h("dead"), h("beef")] } else { vec![] },
        data: if topics { vec![0x01, 0x00, 0xff] } else { vec![] },
        ..Default::default()
    }
}

#[test]
fn decode_empty_typed_receipt() {
    let input = [0x80u8];
    let err = quorum_rlp::decode::<Receipt>(&input).unwrap_err();
    assert_eq!(err.to_string(), "empty typed receipt bytes");
}

fn test_consensus_fields(dec: &Receipt, enc: &Receipt, expect_revert: bool, expect_ps: bool, support_ptm: bool) {
    assert_eq!(enc.status, dec.status);
    assert_eq!(enc.cumulative_gas_used, dec.cumulative_gas_used);
    assert_eq!(enc.bloom, dec.bloom);
    assert_eq!(enc.post_state, dec.post_state);
    assert_eq!(enc.logs.len(), dec.logs.len());
    for (e, d) in enc.logs.iter().zip(&dec.logs) {
        assert_eq!(e.address, d.address);
        assert_eq!(e.topics, d.topics);
        assert_eq!(e.data, d.data);
    }
    if expect_revert {
        assert_eq!(enc.revert_reason, dec.revert_reason);
    } else {
        assert!(dec.revert_reason.is_none(), "RevertReason mismatch, expecting nil");
    }
    if expect_ps {
        compare_ps_receipts(enc.ps_receipts.as_ref().expect("missing psReceipts"), dec.ps_receipts.as_ref().expect("missing"), support_ptm);
    } else {
        assert!(dec.ps_receipts.is_none());
    }
}

fn compare_ps_receipts(enc: &BTreeMap<PrivateStateIdentifier, Receipt>, dec: &BTreeMap<PrivateStateIdentifier, Receipt>, support_ptm: bool) {
    assert_eq!(enc.len(), dec.len());
    for (k, d) in dec {
        let w = &enc[k];
        assert_eq!(d.status, w.status);
        assert_eq!(d.cumulative_gas_used, w.cumulative_gas_used);
        assert_eq!(d.bloom, w.bloom);
        assert_eq!(d.logs.len(), w.logs.len());
        if support_ptm {
            assert_eq!(d.tx_hash, w.tx_hash);
            assert_eq!(d.contract_address, w.contract_address);
        }
    }
}

#[test]
fn legacy_receipt_decoding() {
    let tx = Transaction::new_transaction(1, a(&[1]), u(1), 1, u(1), vec![]);
    let mut receipt = Receipt {
        status: RECEIPT_STATUS_FAILED,
        cumulative_gas_used: 1,
        logs: vec![log(&[0x11], true), log(&[0x01, 0x11], true)],
        tx_hash: tx.hash(),
        contract_address: a(&[0x01, 0x11, 0x11]),
        gas_used: 111111,
        ..Default::default()
    };
    receipt.bloom = create_bloom(std::slice::from_ref(&receipt));

    let storage_encoders: Vec<(&str, Box<dyn Fn(&Receipt) -> Vec<u8>>)> = vec![
        ("StoredReceiptRLP", Box::new(|r: &Receipt| quorum_rlp::encode(&ReceiptForStorage(r.clone())))),
        (
            "V4StoredReceiptRLP",
            Box::new(|r: &Receipt| {
                let mut o = Vec::new();
                quorum_rlp::encode_list(&mut o, |o| {
                    use quorum_rlp::Encodable;
                    let st: &[u8] = if r.status == 1 { &[1] } else { &[] };
                    st.rlp_append(o);
                    r.cumulative_gas_used.rlp_append(o);
                    r.tx_hash.rlp_append(o);
                    r.contract_address.rlp_append(o);
                    quorum_rlp::encode_list(o, |o| r.logs.iter().for_each(|l| l.rlp_append(o)));
                    r.gas_used.rlp_append(o);
                });
                o
            }),
        ),
        (
            "V3StoredReceiptRLP",
            Box::new(|r: &Receipt| {
                let mut o = Vec::new();
                quorum_rlp::encode_list(&mut o, |o| {
                    use quorum_rlp::Encodable;
                    let st: &[u8] = if r.status == 1 { &[1] } else { &[] };
                    st.rlp_append(o);
                    r.cumulative_gas_used.rlp_append(o);
                    r.bloom.rlp_append(o);
                    r.tx_hash.rlp_append(o);
                    r.contract_address.rlp_append(o);
                    quorum_rlp::encode_list(o, |o| r.logs.iter().for_each(|l| l.rlp_append(o)));
                    r.gas_used.rlp_append(o);
                });
                o
            }),
        ),
    ];
    for (name, enc) in storage_encoders {
        let bytes = enc(&receipt);
        let dec: ReceiptForStorage = quorum_rlp::decode(&bytes).unwrap_or_else(|e| panic!("{name}: {e}"));
        test_consensus_fields(&dec.0, &receipt, false, false, false);
    }
}

fn full_log() -> Log {
    Log {
        block_number: 5,
        tx_hash: h("0xabcdef"),
        tx_index: 3,
        block_hash: h("0xabcdef"),
        index: 54,
        removed: true,
        ..log(&[0x11], true)
    }
}

fn new_full_receipt(with_ps: bool, top_revert: bool, ps_revert: bool) -> Receipt {
    let mut r = Receipt {
        status: RECEIPT_STATUS_SUCCESSFUL,
        cumulative_gas_used: 1,
        logs: vec![full_log(), Log { address: a(&[0x01, 0x11]), ..full_log() }],
        tx_hash: h("0xabcdef"),
        contract_address: a(&[0x01, 0x11, 0x11]),
        gas_used: 111111,
        block_hash: h("0xabcdef"),
        block_number: Some(u(14)),
        transaction_index: 4,
        ..Default::default()
    };
    r.bloom = create_bloom(std::slice::from_ref(&r));
    if top_revert {
        r.revert_reason = Some(vec![0x01, 0x00, 0xff]);
    }
    if with_ps {
        let mut p = Receipt {
            status: RECEIPT_STATUS_SUCCESSFUL,
            cumulative_gas_used: 1,
            logs: vec![full_log()],
            tx_hash: h("0xabcdef"),
            contract_address: a(&[0x01, 0x11, 0x11]),
            gas_used: 111111,
            block_hash: h("0xabcdef"),
            block_number: Some(u(14)),
            transaction_index: 4,
            ..Default::default()
        };
        p.bloom = create_bloom(std::slice::from_ref(&p));
        if ps_revert {
            p.revert_reason = Some(vec![0x01, 0x00, 0xff]);
        }
        r.ps_receipts = Some(BTreeMap::from([(psi("myPSI"), p)]));
    }
    r
}

#[test]
fn receipt_for_storage_only_subset_of_fields_preserved() {
    let full = new_full_receipt(false, false, false);
    let bytes = quorum_rlp::encode(&ReceiptForStorage(full.clone()));
    let got: ReceiptForStorage = quorum_rlp::decode(&bytes).unwrap();
    // only a subset of fields are to be encoded, the rest are derived after decoding
    let want = Receipt {
        status: RECEIPT_STATUS_SUCCESSFUL,
        cumulative_gas_used: 1,
        logs: vec![log(&[0x11], true), log(&[0x01, 0x11], true)],
        bloom: full.bloom,
        ..Default::default()
    };
    assert_eq!(got.0, want);
}

fn clear_computed(r: &mut Receipt) {
    r.tx_hash = Hash::ZERO;
    r.block_hash = Hash::ZERO;
    r.block_number = Some(u(u32::MAX as u64));
    r.transaction_index = u32::MAX as u64;
    r.contract_address = Address::ZERO;
    r.gas_used = 0;
    for l in r.logs.iter_mut() {
        l.block_number = u32::MAX as u64;
        l.block_hash = Hash::ZERO;
        l.tx_hash = Hash::ZERO;
        l.tx_index = u32::MAX as u64;
        l.index = u32::MAX as u64;
    }
}

fn test_receipt_fields(r: &Receipt, txs: &[Arc<Transaction>], i: usize, name: &str, hash: Hash, number: u64, signer: &dyn Signer) {
    let tx = &txs[i];
    assert_eq!(r.tx_type, tx.tx_type(), "{name}.Type");
    assert_eq!(r.tx_hash, tx.hash(), "{name}.TxHash");
    assert_eq!(r.block_hash, hash, "{name}.BlockHash");
    assert_eq!(r.block_number, Some(u(number)), "{name}.BlockNumber");
    assert_eq!(r.transaction_index, i as u64, "{name}.TransactionIndex");
    assert_eq!(r.gas_used, tx.gas(), "{name}.GasUsed");
    if tx.to().is_some() {
        assert_eq!(r.contract_address, Address::ZERO, "{name}.ContractAddress");
    }
    let from = sender(signer, tx).unwrap_or_default();
    let ca = quorum_crypto::create_address(from, tx.nonce());
    if tx.to().is_none() {
        assert_eq!(r.contract_address, ca, "{name}.ContractAddress");
    }
    for (j, l) in r.logs.iter().enumerate() {
        assert_eq!(l.block_number, number, "{name}.Logs[{j}].BlockNumber");
        assert_eq!(l.block_hash, hash);
        assert_eq!(l.tx_hash, tx.hash());
        assert_eq!(l.tx_index, i as u64);
    }
}

#[test]
fn derive_fields() {
    let to2 = a(&[2]);
    let to3 = a(&[3]);
    let txs: Vec<Arc<Transaction>> = vec![
        Arc::new(Transaction::new(LegacyTx { nonce: 1, value: u(1), gas: 1, gas_price: u(1), ..Default::default() })),
        Arc::new(Transaction::new(LegacyTx { to: Some(to2), nonce: 2, value: u(2), gas: 2, gas_price: u(2), ..Default::default() })),
        Arc::new(Transaction::new(AccessListTx { to: Some(to3), nonce: 3, value: u(3), gas: 3, gas_price: u(3), ..Default::default() })),
    ];
    let mut receipts = vec![
        Receipt {
            status: RECEIPT_STATUS_FAILED,
            cumulative_gas_used: 1,
            logs: vec![log(&[0x11], false), log(&[0x01, 0x11], false)],
            tx_hash: txs[0].hash(),
            contract_address: a(&[0x01, 0x11, 0x11]),
            gas_used: 1,
            ..Default::default()
        },
        Receipt {
            post_state: Hash([2; 32]).0.to_vec().into_iter().take(0).chain([2u8].into_iter().chain(std::iter::repeat(0).take(31))).collect(),
            cumulative_gas_used: 3,
            logs: vec![log(&[0x22], false), log(&[0x02, 0x22], false)],
            tx_hash: txs[1].hash(),
            contract_address: a(&[0x02, 0x22, 0x22]),
            gas_used: 2,
            ..Default::default()
        },
        Receipt {
            tx_type: ACCESS_LIST_TX_TYPE,
            post_state: [3u8].into_iter().chain(std::iter::repeat(0).take(31)).collect(),
            cumulative_gas_used: 6,
            logs: vec![log(&[0x33], false), log(&[0x03, 0x33], false)],
            tx_hash: txs[2].hash(),
            contract_address: a(&[0x03, 0x33, 0x33]),
            gas_used: 3,
            ..Default::default()
        },
    ];
    let number = 1u64;
    let hash = Hash::from_hex_lossy("0314");
    receipts.iter_mut().for_each(clear_computed);
    crate::derive_fields(&mut receipts, &TEST_CHAIN_CONFIG, hash, number, &txs).unwrap();
    let signer = make_signer(&TEST_CHAIN_CONFIG, &u(number));
    for (i, r) in receipts.iter().enumerate() {
        test_receipt_fields(r, &txs, i, &format!("receipt{i}"), hash, number, signer.as_ref());
    }
    // log index counter
    let idx: Vec<u64> = receipts.iter().flat_map(|r| r.logs.iter().map(|l| l.index)).collect();
    assert_eq!(idx, vec![0, 1, 2, 3, 4, 5]);

    // count mismatch
    let err = crate::derive_fields(&mut receipts[..2], &TEST_CHAIN_CONFIG, hash, number, &txs).unwrap_err();
    assert_eq!(err.to_string(), "transaction and receipt count mismatch");
}

#[test]
fn derive_fields_mps() {
    let pub_t = Transaction::new_contract_creation(1, u(1), 1, u(1), vec![]);
    let mut priv_t = Transaction::new_contract_creation(2, u(2), 2, u(2), vec![]);
    priv_t.set_private();
    let mut psi_t = Transaction::new_transaction(3, a(&[3]), u(3), 3, u(3), vec![]);
    psi_t.set_private();
    let txs: Vec<Arc<Transaction>> = vec![Arc::new(pub_t), Arc::new(priv_t), Arc::new(psi_t)];

    let public_receipt = Receipt {
        status: RECEIPT_STATUS_FAILED,
        cumulative_gas_used: 1,
        logs: vec![log(&[0x11], false), log(&[0x01, 0x11], false)],
        tx_hash: txs[0].hash(),
        contract_address: a(&[0x01, 0x11, 0x11]),
        gas_used: 1,
        ..Default::default()
    };
    let inner_private = Receipt {
        post_state: [2u8].into_iter().chain(std::iter::repeat(0).take(31)).collect(),
        cumulative_gas_used: 3,
        logs: vec![log(&[0x22], false), log(&[0x02, 0x22], false)],
        tx_hash: txs[1].hash(),
        contract_address: a(&[0x02, 0x22, 0x22]),
        gas_used: 2,
        ..Default::default()
    };
    let inner_psi = Receipt {
        post_state: [3u8].into_iter().chain(std::iter::repeat(0).take(31)).collect(),
        cumulative_gas_used: 6,
        logs: vec![log(&[0x33], false), log(&[0x03, 0x33], false)],
        tx_hash: txs[2].hash(),
        contract_address: a(&[0x03, 0x33, 0x33]),
        gas_used: 1,
        ..Default::default()
    };
    // (Go aliases the inner receipt and the parent; the parent carries copies here.)
    let mut psi_receipt = inner_psi.clone();
    psi_receipt.ps_receipts = Some(BTreeMap::from([(psi("psi1"), inner_psi.clone()), (PrivateStateIdentifier::empty_psi(), inner_psi.clone())]));
    let mut private_receipt = inner_private.clone();
    private_receipt.ps_receipts = Some(BTreeMap::from([(PrivateStateIdentifier::empty_psi(), inner_private.clone())]));

    let mut receipts = vec![public_receipt, private_receipt, psi_receipt];
    let number = 1u64;
    let hash = Hash::from_hex_lossy("0314");
    for r in receipts.iter_mut() {
        clear_computed(r);
        for p in r.ps_receipts.iter_mut().flat_map(|m| m.values_mut()) {
            clear_computed(p);
        }
    }
    crate::derive_fields(&mut receipts, &QUORUM_MPS_TEST_CHAIN_CONFIG, hash, number, &txs).unwrap();
    let signer = make_signer(&QUORUM_MPS_TEST_CHAIN_CONFIG, &u(number));
    for (i, r) in receipts.iter().enumerate() {
        test_receipt_fields(r, &txs, i, &format!("receipt{i}"), hash, number, signer.as_ref());
    }
    // check psi info on public and private receipt
    assert!(receipts[0].ps_receipts.is_none());
    let priv_rec = &receipts[1];
    let ps = priv_rec.ps_receipts.as_ref().unwrap();
    assert_eq!(ps.len(), 1);
    assert!(ps.contains_key(&PrivateStateIdentifier::empty_psi()));
    for p in ps.values() {
        test_receipt_fields(p, &txs, 1, "privateReceipt", hash, number, signer.as_ref());
    }
    // check psi info on private mps receipt
    let ps = receipts[2].ps_receipts.as_ref().unwrap();
    assert_eq!(ps.len(), 2);
    assert!(ps.contains_key(&PrivateStateIdentifier::empty_psi()));
    assert!(ps.contains_key(&psi("psi1")));
    for p in ps.values() {
        test_receipt_fields(p, &txs, 2, "psiReceipt", hash, number, signer.as_ref());
    }
}

#[test]
fn typed_receipt_encoding_decoding() {
    let payload = hex_payload();
    let mut b = &payload[..];
    let bundle: Vec<Receipt> = quorum_rlp::decode_vec(&mut b).unwrap();
    assert!(b.is_empty());
    assert_eq!(bundle.len(), 4);
    for (i, r) in bundle.iter().enumerate() {
        assert_eq!(r.tx_type, 1, "bundle {i}");
    }
    // re-encoding reproduces the payload
    let mut out = Vec::new();
    quorum_rlp::encode_list(&mut out, |o| {
        use quorum_rlp::Encodable;
        bundle.iter().for_each(|r| r.rlp_append(o))
    });
    assert_eq!(out, payload);
}

fn hex_payload() -> Vec<u8> {
    let z = "0".repeat(512);
    let r = |gas: &str, extra: &str| format!("b9{extra}01f9{}01{gas}b90100{z}c0", if extra == "010c" { "0108" } else { "0109" });
    let s = format!(
        "f9043e{}{}{}{}",
        r("8262d4", "010c"),
        r("82cd14", "010c"),
        r("83013754", "010d"),
        r("8301a194", "010d")
    );
    quorum_common::hexutil::from_hex_lossy(&s)
}

#[test]
fn quorum_receipt_extra_data_decoding_success() {
    let tx = Transaction::new_transaction(1, a(&[1]), u(1), 1, u(1), vec![]);
    let mut ps1 = Receipt {
        status: RECEIPT_STATUS_FAILED,
        cumulative_gas_used: 1,
        logs: vec![log(&[0x11], true), log(&[0x01, 0x11], true)],
        tx_hash: tx.hash(),
        contract_address: a(&[0x01, 0x11, 0x11]),
        gas_used: 111111,
        ..Default::default()
    };
    ps1.bloom = create_bloom(std::slice::from_ref(&ps1));
    let extra = QuorumReceiptExtraData {
        revert_reason: Some(b"arbitrary reason".to_vec()),
        ps_receipts: Some(BTreeMap::from([(psi("psi1"), ps1)])),
    };
    let data = quorum_rlp::encode(&extra);
    let dec: QuorumReceiptExtraData = quorum_rlp::decode(&data).unwrap();
    assert_eq!(dec.revert_reason.as_deref(), Some(&b"arbitrary reason"[..]));
    assert!(dec.ps_receipts.as_ref().unwrap().contains_key(&psi("psi1")));
    compare_ps_receipts(dec.ps_receipts.as_ref().unwrap(), extra.ps_receipts.as_ref().unwrap(), true);
    assert!(!extra.is_empty());
    assert!(QuorumReceiptExtraData::default().is_empty());
}

#[test]
fn quorum_receipt_extra_data_decoding_fail_unknown_version() {
    // storedQuorumReceiptExtraDataV1RLP{Version: 2, RevertReason: "arbitrary reason"}
    let mut data = Vec::new();
    quorum_rlp::encode_list(&mut data, |o| {
        use quorum_rlp::Encodable;
        2u64.rlp_append(o);
        o.push(0xc0);
        b"arbitrary reason".as_slice().rlp_append(o);
    });
    let err = quorum_rlp::decode::<QuorumReceiptExtraData>(&data).unwrap_err();
    assert_eq!(err.to_string(), "unknown version 2");
}

#[test]
fn quorum_receipt_extra_data_decoding_fail_garbage() {
    let err = quorum_rlp::decode::<QuorumReceiptExtraData>(b"arbitrary data").unwrap_err();
    // the garbage is not a single value; Go decodes `a` (a Byte) from the stream first
    let _ = err;
    let err = quorum_rlp::decode::<QuorumReceiptExtraData>(&[0x61]).unwrap_err();
    assert_eq!(err.to_string(), "unexpected content type (expecting list) 0");
}

#[test]
fn extra_data_with_ps_receipt_roundtrip_and_revert() {
    let full = new_full_receipt(true, true, true);
    let extra = QuorumReceiptExtraData { ps_receipts: full.ps_receipts.clone(), revert_reason: full.revert_reason.clone() };
    let dec: QuorumReceiptExtraData = quorum_rlp::decode(&quorum_rlp::encode(&extra)).unwrap();
    assert_eq!(dec.revert_reason, full.revert_reason);
    let p = &dec.ps_receipts.as_ref().unwrap()[&psi("myPSI")];
    let w = &full.ps_receipts.as_ref().unwrap()[&psi("myPSI")];
    assert_eq!(p.revert_reason, w.revert_reason);
    assert_eq!(p.tx_hash, w.tx_hash);
    assert_eq!(p.logs[0].psi, psi("myPSI"));
    let mut r = Receipt::default();
    r.fill_receipt_extra_data_from_storage(Some(&dec));
    assert_eq!(r.revert_reason, full.revert_reason);
    assert!(r.ps_receipts.is_some());
}

#[test]
fn mps_v1_storage_roundtrip() {
    let full = new_full_receipt(true, false, false);
    let enc = quorum_rlp::encode(&ReceiptForStorageMPSV1(full.clone()));
    let dec: ReceiptForStorage = quorum_rlp::decode(&enc).unwrap();
    test_consensus_fields(&dec.0, &full, false, true, false);
    // without PS receipts it is the plain storage encoding
    let plain = new_full_receipt(false, false, false);
    assert_eq!(quorum_rlp::encode(&ReceiptForStorageMPSV1(plain.clone())), quorum_rlp::encode(&ReceiptForStorage(plain)));
}

#[test]
fn consensus_rlp_roundtrip_and_json() {
    let mut r = new_full_receipt(false, false, false);
    r.tx_type = ACCESS_LIST_TX_TYPE;
    let enc = quorum_rlp::encode(&r);
    let dec: Receipt = quorum_rlp::decode(&enc).unwrap();
    assert_eq!(dec.tx_type, 1);
    assert_eq!(dec.bloom, r.bloom);
    assert_eq!(dec.status, 1);

    let mut bad = r.clone();
    bad.tx_type = 7;
    let mut out = Vec::new();
    assert_eq!(bad.encode_rlp(&mut out), Err(Error::TxTypeNotSupported));

    // JSON
    let j = serde_json::to_string(&r).unwrap();
    assert!(j.starts_with("{\"type\":\"0x1\",\"root\":\"0x\",\"status\":\"0x1\""), "{j}");
    let back: Receipt = serde_json::from_str(&j).unwrap();
    assert_eq!(back.tx_hash, r.tx_hash);
    assert_eq!(back.block_number, r.block_number);
    assert_eq!(back.logs.len(), 2);
    let e = serde_json::from_str::<Receipt>("{}").unwrap_err().to_string();
    assert!(e.contains("missing required field 'cumulativeGasUsed' for Receipt"), "{e}");
    let legacy = Receipt::new(&[], false, 5);
    assert!(!serde_json::to_string(&legacy).unwrap().contains("\"type\""));
    assert!(!serde_json::to_string(&legacy).unwrap().contains("blockNumber"));
}

#[test]
fn derive_sha_receipts_and_bloom() {
    let r = new_full_receipt(false, false, false);
    let rs = vec![r.clone(), r];
    let mut buf = Vec::new();
    rs.encode_index(1, &mut buf);
    assert_eq!(buf, quorum_rlp::encode(&rs[1]));
    let flat = flatten(&rs);
    assert_eq!(flat.len(), 2);
}
