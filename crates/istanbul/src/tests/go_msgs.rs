//! Go differential for every message type: View, Subject, Preprepare (istanbul), the IBFT
//! envelope and the four QBFT messages plus the signed round change payload. Valid encodings
//! made by the Go code must decode and re-encode byte-identically in Rust, with the same
//! signing payloads; mutated encodings must be accepted or refused by both, with identical
//! re-encodings when accepted.

use super::oracle::*;
use crate::ibft_types;
use crate::qbft_types::{self, QbftMessage};
use crate::types::{Preprepare, Subject, View};
use quorum_rlp::Encodable;
use serde_json::Value;

/// What the Go `redecode` prints for the bytes (`error: ...` or `<hex>[ <hex>]`), computed by Rust.
fn rust_redecode(kind: &str, data: &[u8]) -> Result<String, String> {
    fn rt<T: quorum_rlp::Decodable + Encodable>(data: &[u8]) -> Result<String, String> {
        quorum_rlp::decode::<T>(data).map(|v| hex::encode(quorum_rlp::encode(&v))).map_err(|e| e.to_string())
    }
    match kind {
        "view" => rt::<View>(data),
        "subject" => rt::<Subject>(data),
        "preprepare" => rt::<Preprepare>(data),
        "ibft-message" => {
            let m = ibft_types::Message::from_payload(data, None).map_err(|e| e.to_string())?;
            Ok(format!("{} {}", hex::encode(m.payload()), hex::encode(m.payload_no_sig())))
        }
        "qbft-signed-roundchange" => {
            let p = quorum_rlp::decode::<qbft_types::SignedRoundChangePayload>(data).map_err(|e| e.to_string())?;
            Ok(format!("{} {}", hex::encode(quorum_rlp::encode(&p)), hex::encode(p.payload_for_signing())))
        }
        k if k.starts_with("qbft-") => {
            let code = match k {
                "qbft-prepare" => qbft_types::PREPARE_CODE,
                "qbft-commit" => qbft_types::COMMIT_CODE,
                "qbft-preprepare" => qbft_types::PREPREPARE_CODE,
                "qbft-roundchange" => qbft_types::ROUND_CHANGE_CODE,
                _ => unreachable!(),
            };
            let m = qbft_types::decode(code, data).map_err(|e| e.to_string())?;
            Ok(format!("{} {}", hex::encode(quorum_rlp::encode(&m)), hex::encode(m.encode_payload_for_signing())))
        }
        _ => panic!("kind {kind}"),
    }
}

fn splitmix(x: &mut u64) -> u64 {
    *x = x.wrapping_add(0x9e3779b97f4a7c15);
    let mut z = *x;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
    z ^ (z >> 31)
}

fn mutate(data: &[u8], s: &mut u64) -> Vec<u8> {
    let mut b = data.to_vec();
    match splitmix(s) % 5 {
        0 if !b.is_empty() => {
            let i = (splitmix(s) as usize) % b.len();
            b[i] ^= 1 << (splitmix(s) % 8);
        }
        1 if !b.is_empty() => {
            let i = (splitmix(s) as usize) % b.len();
            b[i] = splitmix(s) as u8;
        }
        2 if !b.is_empty() => {
            let n = (splitmix(s) as usize) % b.len();
            b.truncate(n);
        }
        3 => b.push(splitmix(s) as u8),
        _ if b.len() > 2 => {
            let i = (splitmix(s) as usize) % b.len();
            b.remove(i);
        }
        _ => {}
    }
    b
}

#[test]
fn go_messages_roundtrip_and_mutations() {
    if oracle_disabled("go_messages_roundtrip_and_mutations") {
        return;
    }
    let mut kinds = std::collections::BTreeMap::<String, usize>::new();
    let (mut both_ok, mut both_err, mut known_tx_divergence) = (0usize, 0usize, 0usize);
    for seed in 1..=3 {
        let doc: Vec<Value> = serde_json::from_slice(&oracle(&["msgs", &seed.to_string(), "30"])).unwrap();
        let mut mutated: Vec<(String, Vec<u8>)> = Vec::new();
        let mut s = seed as u64 * 7919;
        for v in &doc {
            let kind = v["kind"].as_str().unwrap();
            let data = hex::decode(v["rlp"].as_str().unwrap()).unwrap();
            *kinds.entry(kind.to_string()).or_default() += 1;
            // the Go made bytes decode and re-encode identically, with the same signing payload
            let got = rust_redecode(kind, &data).unwrap_or_else(|e| panic!("{kind}: Rust cannot decode Go's bytes: {e}"));
            let want = match v.get("signing") {
                Some(sg) => match kind {
                    "ibft-message" => format!("{} {}", hex::encode(&data), sg.as_str().unwrap()),
                    k if k.starts_with("qbft-") => format!("{} {}", hex::encode(&data), sg.as_str().unwrap()),
                    _ => hex::encode(&data),
                },
                None => hex::encode(&data),
            };
            assert_eq!(got, want, "{kind}: re-encoding / signing payload differs from Go's");
            for _ in 0..40 {
                mutated.push((kind.to_string(), mutate(&data, &mut s)));
            }
        }
        // Go decides on the mutated bytes
        let input: String = mutated.iter().map(|(k, d)| format!("{k} {}\n", if d.is_empty() { "00".to_string() } else { hex::encode(d) })).collect();
        let answers = oracle_stdin(&["redecode"], &input);
        assert_eq!(answers.len(), mutated.len());
        for ((kind, data), go) in mutated.iter().zip(answers.iter()) {
            let data = if data.is_empty() { vec![0u8] } else { data.clone() };
            let rs = rust_redecode(kind, &data);
            match (&rs, go.strip_prefix("error: ")) {
                (Ok(r), None) => {
                    assert_eq!(r, go, "{kind}: accepted by both but different output for {}", hex::encode(&data));
                    both_ok += 1;
                }
                (Err(_), Some(_)) => both_err += 1,
                // Known divergence outside this crate: `quorum_rlp::decode_vec` takes the bare
                // "too few elements" error of a malformed *element* for the end of the list, so a
                // block whose transaction list holds a short transaction decodes (without it).
                (Ok(_), Some(e)) if e.contains("too few elements for types.LegacyTx") => known_tx_divergence += 1,
                (Ok(_), Some(e)) => panic!("{kind}: Go refuses ({e}) but Rust accepts {}", hex::encode(&data)),
                (Err(e), None) => panic!("{kind}: Go accepts but Rust refuses ({e}) {}", hex::encode(&data)),
            }
        }
    }
    eprintln!("istanbul message vectors: {kinds:?}; mutated encodings: {both_ok} accepted by both, {both_err} refused by both, {known_tx_divergence} short-transaction blocks (known quorum_rlp::decode_vec divergence)");
    assert!(both_ok > 0 && both_err > 0);
}
