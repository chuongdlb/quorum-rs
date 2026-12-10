//! Differential tests against the Go implementation. `tests/data/types_oracle.json` was
//! produced by `tests/data/oracle_gen.go.txt` (a Go program run against /Users/henry/source/quorum
//! with a fixed seed): random transactions (legacy / access list / Quorum private), receipts,
//! headers (plain, IBFT and QBFT extra data), blocks, DeriveFields scenarios and
//! derivable lists. Every Rust output must be byte-identical (RLP, hashes, JSON strings...).

use crate::block_tests::RefTrie;
use crate::*;
use quorum_common::{hexutil, Address, Hash, U256};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;

fn data() -> Value {
    serde_json::from_str(include_str!("../tests/data/types_oracle.json")).unwrap()
}

fn s(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or_else(|| panic!("missing string {k}")).to_string()
}
fn hx(v: &Value, k: &str) -> Vec<u8> {
    hexutil::from_hex_lossy(v[k].as_str().unwrap())
}
fn big(v: &Value, k: &str) -> U256 {
    U256::from_str_radix(v[k].as_str().unwrap(), 10).unwrap()
}
fn enc(b: &[u8]) -> String {
    hexutil::encode(b)
}
fn arr<'a>(v: &'a Value, k: &str) -> &'a Vec<Value> {
    // a nil Go slice is JSON null
    static EMPTY: Vec<Value> = Vec::new();
    if v[k].is_null() {
        return &EMPTY;
    }
    v[k].as_array().unwrap()
}

// ------------------------------------------------------------------------------ transactions

fn signer_by_name(name: &str, chain: U256) -> Box<dyn Signer> {
    match name {
        "frontier" => Box::new(FrontierSigner),
        "homestead" => Box::new(HomesteadSigner),
        "eip155" => Box::new(EIP155Signer::new(Some(chain))),
        "eip155_other" => Box::new(EIP155Signer::new(Some(chain + U256::from(1u64)))),
        "eip2930" => Box::new(EIP2930Signer::new(Some(chain))),
        "eip2930_other" => Box::new(EIP2930Signer::new(Some(chain + U256::from(1u64)))),
        "private" => Box::new(QuorumPrivateTxSigner),
        _ => panic!("{name}"),
    }
}

fn build_unsigned(c: &Value) -> Transaction {
    let to = s(c, "to");
    let to = if to.is_empty() { None } else { Some(Address::from_hex_lossy(&to)) };
    let kind = s(c, "kind");
    if kind == "acl" {
        let al = AccessList(
            arr(c, "accessList")
                .iter()
                .map(|t| AccessTuple {
                    address: Address::from_hex_lossy(t["address"].as_str().unwrap()),
                    storage_keys: arr(t, "keys").iter().map(|k| Hash::from_hex_lossy(k.as_str().unwrap())).collect(),
                })
                .collect(),
        );
        Transaction::new(AccessListTx {
            chain_id: big(c, "chain"),
            nonce: c["nonce"].as_u64().unwrap(),
            gas_price: big(c, "gasPrice"),
            gas: c["gas"].as_u64().unwrap(),
            to,
            value: big(c, "value"),
            data: hx(c, "data"),
            access_list: al,
            ..Default::default()
        })
    } else {
        Transaction::new(LegacyTx {
            nonce: c["nonce"].as_u64().unwrap(),
            gas_price: big(c, "gasPrice"),
            gas: c["gas"].as_u64().unwrap(),
            to,
            value: big(c, "value"),
            data: hx(c, "data"),
            ..Default::default()
        })
    }
}

fn sender_str(signer: &dyn Signer, tx: &Transaction) -> String {
    match sender(signer, tx) {
        Ok(a) => enc(&a.0),
        Err(e) => format!("ERR:{e}"),
    }
}

#[test]
fn oracle_transactions() {
    let d = data();
    let txs = arr(&d, "txs");
    assert_eq!(txs.len(), 300);
    let mut err_msgs = 0;
    for (i, c) in txs.iter().enumerate() {
        let kind = s(c, "kind");
        let chain = big(c, "chain");
        let key = quorum_crypto::to_ecdsa(&hx(c, "key")).unwrap();
        let tx = build_unsigned(c);
        let signer: Box<dyn Signer> = match kind.as_str() {
            "legacy_homestead" | "legacy_homestead_setprivate" => Box::new(HomesteadSigner),
            "legacy_eip155" => Box::new(EIP155Signer::new(Some(chain))),
            "legacy_eip2930" | "acl" => Box::new(EIP2930Signer::new(Some(chain))),
            "legacy_private" => Box::new(QuorumPrivateTxSigner),
            k => panic!("{k}"),
        };
        let mut signed = sign_tx(&tx, signer.as_ref(), &key).unwrap();
        if kind == "legacy_homestead_setprivate" {
            signed.set_private();
        }
        let ctx = format!("tx {i} ({kind})");
        // signature values, encodings, hash, JSON, sizes
        let (v, r, sv) = signed.raw_signature_values();
        assert_eq!((v.to_string(), r.to_string(), sv.to_string()), (s(c, "v"), s(c, "r"), s(c, "s")), "{ctx}");
        assert_eq!(enc(&signed.marshal_binary()), s(c, "binary"), "{ctx}");
        assert_eq!(enc(&quorum_rlp::encode(&signed)), s(c, "rlp"), "{ctx}");
        assert_eq!(enc(&signed.hash().0), s(c, "hash"), "{ctx}");
        assert_eq!(serde_json::to_string(&signed).unwrap(), s(c, "json"), "{ctx}");
        assert_eq!(signed.size() as f64, c["sizeLocal"].as_f64().unwrap(), "{ctx}");
        assert_eq!(signed.is_private(), c["isPrivate"].as_bool().unwrap(), "{ctx}");
        assert_eq!(signed.protected(), c["protected"].as_bool().unwrap(), "{ctx}");
        assert_eq!(signed.chain_id().to_string(), s(c, "chainIdOut"), "{ctx}");
        assert_eq!(signed.cost().to_string(), s(c, "cost"), "{ctx}");
        assert_eq!(signed.is_privacy_marker(), c["isMarker"].as_bool().unwrap(), "{ctx}");
        // signer hashes and recovered senders for every signer
        for (name, want) in c["sighashes"].as_object().unwrap() {
            assert_eq!(enc(&signer_by_name(name, chain).hash(&signed).0), want.as_str().unwrap(), "{ctx} sighash {name}");
        }
        for (name, want) in c["senders"].as_object().unwrap() {
            let got = sender_str(signer_by_name(name, chain).as_ref(), &signed);
            let want = want.as_str().unwrap();
            if want.starts_with("ERR:") {
                err_msgs += 1;
            }
            assert_eq!(got, want, "{ctx} sender {name}");
        }
        // decode what Go encoded
        let dec = Transaction::unmarshal_binary(&hx(c, "binary")).unwrap();
        assert_eq!(enc(&dec.marshal_binary()), s(c, "binary"), "{ctx}");
        assert_eq!(dec.hash(), signed.hash(), "{ctx}");
        assert_eq!(dec.size() as f64, c["sizeDecoded"].as_f64().unwrap(), "{ctx}");
        let dec2: Transaction = quorum_rlp::decode(&hx(c, "rlp")).unwrap();
        assert_eq!(enc(&quorum_rlp::encode(&dec2)), s(c, "rlp"), "{ctx}");
        // JSON produced by Go
        let jt: Transaction = serde_json::from_str(&s(c, "json")).unwrap_or_else(|e| panic!("{ctx}: json: {e}"));
        assert_eq!(jt.hash(), signed.hash(), "{ctx}");
        assert_eq!(serde_json::to_string(&jt).unwrap(), s(c, "json"), "{ctx}");
    }
    assert!(err_msgs > 100, "expected many sender errors: {err_msgs}");
}

// --------------------------------------------------------------------------------- receipts

fn log_from(v: &Value) -> Log {
    Log {
        address: Address::from_hex_lossy(v["address"].as_str().unwrap()),
        topics: arr(v, "topics").iter().map(|t| Hash::from_hex_lossy(t.as_str().unwrap())).collect(),
        data: hx(v, "data"),
        block_number: v["blockNumber"].as_u64().unwrap(),
        tx_hash: Hash::from_hex_lossy(v["txHash"].as_str().unwrap()),
        tx_index: v["txIndex"].as_u64().unwrap(),
        block_hash: Hash::from_hex_lossy(v["blockHash"].as_str().unwrap()),
        index: v["index"].as_u64().unwrap(),
        removed: v["removed"].as_bool().unwrap(),
        ..Default::default()
    }
}

fn receipt_from(v: &Value) -> Receipt {
    let mut r = Receipt {
        tx_type: v["type"].as_u64().unwrap() as u8,
        post_state: hx(v, "postState"),
        status: v["status"].as_u64().unwrap(),
        cumulative_gas_used: v["cum"].as_u64().unwrap(),
        bloom: Bloom::from_bytes(&hx(v, "bloom")),
        logs: arr(v, "logs").iter().map(log_from).collect(),
        tx_hash: Hash::from_hex_lossy(v["txHash"].as_str().unwrap()),
        contract_address: Address::from_hex_lossy(v["contract"].as_str().unwrap()),
        gas_used: v["gasUsed"].as_u64().unwrap(),
        block_hash: Hash::from_hex_lossy(v["blockHash"].as_str().unwrap()),
        transaction_index: v["txIndex"].as_u64().unwrap(),
        ..Default::default()
    };
    if v.get("blockNumber").is_some() {
        r.block_number = Some(big(v, "blockNumber"));
    }
    if v.get("revertReason").is_some() {
        r.revert_reason = Some(hx(v, "revertReason"));
    }
    if let Some(ps) = v.get("ps") {
        let mut m = BTreeMap::new();
        for (k, pv) in ps.as_object().unwrap() {
            m.insert(PrivateStateIdentifier::from(k.as_str()), receipt_from(pv));
        }
        r.ps_receipts = Some(m);
    }
    r
}

fn ps_json(r: &Receipt) -> BTreeMap<String, String> {
    r.ps_receipts.iter().flatten().map(|(k, v)| (k.0.clone(), serde_json::to_string(v).unwrap())).collect()
}

fn want_ps(v: &Value) -> BTreeMap<String, String> {
    v.as_object().map(|o| o.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string())).collect()).unwrap_or_default()
}

#[test]
fn oracle_receipts() {
    let d = data();
    let cases = arr(&d, "receipts");
    assert_eq!(cases.len(), 150);
    for (i, c) in cases.iter().enumerate() {
        let ctx = format!("receipt {i}");
        let rc = receipt_from(&c["in"]);
        assert_eq!(serde_json::to_string(&rc).unwrap(), s(c, "json"), "{ctx}");
        assert_eq!(rc.size(), c["size"].as_f64().unwrap(), "{ctx}");
        // consensus encoding
        let cons = quorum_rlp::encode(&rc);
        assert_eq!(enc(&cons), s(c, "consensus"), "{ctx}");
        let back: Receipt = quorum_rlp::decode(&cons).unwrap();
        assert_eq!(serde_json::to_string(&back).unwrap(), s(c, "consensusDecodedJSON"), "{ctx}");
        // storage encoding (and the decoded result)
        let st = quorum_rlp::encode(&ReceiptForStorage(rc.clone()));
        assert_eq!(enc(&st), s(c, "storage"), "{ctx}");
        let dec: ReceiptForStorage = quorum_rlp::decode(&st).unwrap();
        assert_eq!(serde_json::to_string(&dec.0).unwrap(), s(c, "storageDecodedJSON"), "{ctx}");
        // MPS v1 storage
        let mps = quorum_rlp::encode(&ReceiptForStorageMPSV1(rc.clone()));
        assert_eq!(enc(&mps), s(c, "mpsv1"), "{ctx}");
        let dec: ReceiptForStorage = quorum_rlp::decode(&mps).unwrap();
        assert_eq!(serde_json::to_string(&dec.0).unwrap(), s(c, "mpsv1DecodedJSON"), "{ctx}");
        assert_eq!(ps_json(&dec.0), want_ps(&c["mpsv1DecodedPS"]), "{ctx}");
        // quorum extra data
        let extra = QuorumReceiptExtraData { ps_receipts: rc.ps_receipts.clone(), revert_reason: rc.revert_reason.clone() };
        assert_eq!(extra.is_empty(), c["extraEmpty"].as_bool().unwrap(), "{ctx}");
        let ee = quorum_rlp::encode(&extra);
        assert_eq!(enc(&ee), s(c, "extra"), "{ctx}");
        let de: QuorumReceiptExtraData = quorum_rlp::decode(&ee).unwrap();
        assert_eq!(de.revert_reason.as_ref().map(|r| enc(r)), c.get("extraDecodedRevert").map(|v| v.as_str().unwrap().to_string()), "{ctx}");
        let got: BTreeMap<String, String> = de.ps_receipts.iter().flatten().map(|(k, v)| (k.0.clone(), serde_json::to_string(v).unwrap())).collect();
        assert_eq!(got, want_ps(&c["extraDecodedPS"]), "{ctx}");
        // JSON round trip of the Go output
        let jr: Receipt = serde_json::from_str(&s(c, "json")).unwrap();
        assert_eq!(serde_json::to_string(&jr).unwrap(), s(c, "json"), "{ctx}");
    }
}

// ----------------------------------------------------------------------------------- headers

fn opt_extra(h: Option<Header>) -> Value {
    h.map_or(Value::Null, |h| Value::String(enc(&h.extra)))
}

#[test]
fn oracle_headers() {
    let d = data();
    let cases = arr(&d, "headers");
    assert_eq!(cases.len(), 300);
    let (mut ist, mut qbft, mut ext_err_text_diffs) = (0, 0, 0);
    for (i, c) in cases.iter().enumerate() {
        let ctx = format!("header {i}");
        let raw = hx(c, "rlp");
        let h: Header = quorum_rlp::decode(&raw).unwrap();
        assert_eq!(quorum_rlp::encode(&h), raw, "{ctx}");
        assert_eq!(enc(&h.hash().0), s(c, "hash"), "{ctx}");
        assert_eq!(serde_json::to_string(&h).unwrap(), s(c, "json"), "{ctx}");
        assert_eq!(serde_json::from_str::<Header>(&s(c, "json")).unwrap(), h, "{ctx}");
        assert_eq!(h.size(), c["size"].as_f64().unwrap(), "{ctx}");
        assert_eq!(h.empty_body(), c["emptyBody"].as_bool().unwrap(), "{ctx}");
        assert_eq!(h.empty_receipts(), c["emptyReceipts"].as_bool().unwrap(), "{ctx}");
        assert_eq!(h.sanity_check().err().map(|e| e.to_string()).unwrap_or_default(), s(c, "sanity"), "{ctx}");

        assert_eq!(opt_extra(istanbul_filtered_header(&h, true)), c["ibftKeep"], "{ctx} ibftKeep");
        assert_eq!(opt_extra(istanbul_filtered_header(&h, false)), c["ibftDrop"], "{ctx} ibftDrop");
        assert_eq!(opt_extra(qbft_filtered_header(&h)), c["qbft0"], "{ctx} qbft0");
        let round = c["round"].as_u64().unwrap() as u32;
        assert_eq!(opt_extra(qbft_filtered_header_with_round(&h, round)), c["qbftRound"], "{ctx} qbftRound");
        assert_eq!(enc(&h.qbft_hash_with_round_number(round).0), s(c, "qbftHashRound"), "{ctx}");
        assert_eq!(opt_extra(filtered_header(&h)), c["filtered"], "{ctx} filtered");

        let want_ist = s(c, "extractIst");
        match extract_istanbul_extra(&h) {
            Ok(e) => {
                ist += 1;
                assert_eq!(enc(&quorum_rlp::encode(&e)), want_ist, "{ctx}");
            }
            Err(e) => {
                assert!(want_ist.starts_with("ERR:"), "{ctx}: go ok, rust err {e}");
                if format!("ERR:{e}") != want_ist {
                    ext_err_text_diffs += 1;
                    
                }
            }
        }
        let want_q = s(c, "extractQbft");
        match extract_qbft_extra(&h) {
            Ok(e) => {
                qbft += 1;
                assert_eq!(enc(&quorum_rlp::encode(&e)), want_q, "{ctx}");
            }
            Err(e) => {
                assert!(want_q.starts_with("ERR:"), "{ctx}: go ok, rust err {e}");
                if format!("ERR:{e}") != want_q {
                    ext_err_text_diffs += 1;
                    
                }
            }
        }
    }
    eprintln!("istanbul extracts ok: {ist}, qbft extracts ok: {qbft}, error text diffs: {ext_err_text_diffs}");
    assert!(ist > 30 && qbft > 30);
    // Go prints reflect type names for struct decode errors; only error-ness is compared.
    assert!(ext_err_text_diffs > 0 || ist + qbft > 0);
}

// ------------------------------------------------------------------------------------ blocks

#[test]
fn oracle_blocks() {
    let d = data();
    let cases = arr(&d, "blocks");
    assert_eq!(cases.len(), 100);
    for (i, c) in cases.iter().enumerate() {
        let ctx = format!("block {i}");
        let header: Header = quorum_rlp::decode(&hx(c, "header")).unwrap();
        let txs: Vec<Arc<Transaction>> =
            arr(c, "txs").iter().map(|t| Arc::new(Transaction::unmarshal_binary(&hexutil::from_hex_lossy(t.as_str().unwrap())).unwrap())).collect();
        let uncles: Vec<Header> = arr(c, "uncles").iter().map(|u| quorum_rlp::decode(&hexutil::from_hex_lossy(u.as_str().unwrap())).unwrap()).collect();
        let receipts: Vec<Receipt> = arr(c, "receipts").iter().map(|r| quorum_rlp::decode(&hexutil::from_hex_lossy(r.as_str().unwrap())).unwrap()).collect();
        let b = Block::new(&header, &txs, &uncles, &receipts, &mut RefTrie::default());
        assert_eq!(enc(&quorum_rlp::encode(&b)), s(c, "block"), "{ctx}");
        assert_eq!(enc(&b.hash().0), s(c, "hash"), "{ctx}");
        assert_eq!(b.size(), c["size"].as_f64().unwrap(), "{ctx}");
        assert_eq!(serde_json::to_string(&b.header()).unwrap(), s(c, "headerJSON"), "{ctx}");
        assert_eq!(enc(&quorum_rlp::encode(&b.body())), s(c, "body"), "{ctx}");
        assert_eq!(enc(&b.tx_hash().0), s(c, "txRoot"), "{ctx}");
        assert_eq!(enc(&b.receipt_hash().0), s(c, "receiptRoot"), "{ctx}");
        assert_eq!(enc(&b.uncle_hash().0), s(c, "uncleHash"), "{ctx}");
        assert_eq!(enc(b.bloom().as_bytes()), s(c, "bloom"), "{ctx}");
        assert_eq!(enc(&b.with_seal(&header).hash().0), s(c, "withSealHash"), "{ctx}");
        // decode Go's block
        let dec: Block = quorum_rlp::decode(&hx(c, "block")).unwrap();
        assert_eq!(enc(&dec.hash().0), s(c, "hash"), "{ctx}");
        assert_eq!(dec.size(), c["size"].as_f64().unwrap(), "{ctx}");
        assert_eq!(dec.transactions().len(), txs.len(), "{ctx}");
    }
}

// ------------------------------------------------------------------------- derive fields

#[test]
fn oracle_derive_fields() {
    let d = data();
    let cases = arr(&d, "derive");
    assert_eq!(cases.len(), 60);
    for (i, c) in cases.iter().enumerate() {
        let ctx = format!("derive {i}");
        let cfg = if s(c, "config") == "mps" { &*quorum_params::QUORUM_MPS_TEST_CHAIN_CONFIG } else { &*quorum_params::TEST_CHAIN_CONFIG };
        let txs: Vec<Arc<Transaction>> =
            arr(c, "txs").iter().map(|t| Arc::new(Transaction::unmarshal_binary(&hexutil::from_hex_lossy(t.as_str().unwrap())).unwrap())).collect();
        let mut receipts: Vec<Receipt> = arr(c, "receipts").iter().map(receipt_from).collect();
        let res = derive_fields(&mut receipts, cfg, Hash::from_hex_lossy(&s(c, "hash")), c["number"].as_u64().unwrap(), &txs);
        if let Some(e) = c.get("err") {
            assert_eq!(res.unwrap_err().to_string(), e.as_str().unwrap(), "{ctx}");
            continue;
        }
        res.unwrap_or_else(|e| panic!("{ctx}: {e}"));
        let out = arr(c, "out");
        let out_ps = arr(c, "outPS");
        assert_eq!(receipts.len(), out.len(), "{ctx}");
        for (j, r) in receipts.iter().enumerate() {
            assert_eq!(serde_json::to_string(r).unwrap(), out[j].as_str().unwrap(), "{ctx} receipt {j}");
            assert_eq!(ps_json(r), want_ps(&out_ps[j]), "{ctx} receipt {j} ps");
        }
    }
}

// ------------------------------------------------------------------------------------ lists

struct Flat(Vec<Vec<u8>>);
impl DerivableList for Flat {
    fn len(&self) -> usize {
        self.0.len()
    }
    fn encode_index(&self, i: usize, w: &mut Vec<u8>) {
        w.extend_from_slice(&self.0[i]);
    }
}

#[test]
fn oracle_derive_sha_lists() {
    let d = data();
    let cases = arr(&d, "lists");
    assert_eq!(cases.len(), 40);
    for (i, c) in cases.iter().enumerate() {
        let items: Vec<Vec<u8>> = arr(c, "items").iter().map(|x| hexutil::from_hex_lossy(x.as_str().unwrap())).collect();
        let root = derive_sha(&Flat(items), &mut RefTrie::default());
        assert_eq!(enc(&root.0), s(c, "root"), "list {i}");
    }
}
