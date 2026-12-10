//! RLP typed-decoder probe (audit 1), Rust side of `../go/main.go dec`.
//! Usage: audit-rlp-typed CORPUS OUT
use quorum_types::{Block, Body, Header, Receipt, ReceiptForStorage, Transaction};
use sha2::{Digest, Sha256};
use std::io::{BufRead, Write};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let input = std::io::BufReader::new(std::fs::File::open(&a[1]).unwrap());
    let mut w = std::io::BufWriter::new(std::fs::File::create(&a[2]).unwrap());
    for (i, l) in input.lines().enumerate() {
        let l = l.unwrap();
        let (kind, hx) = l.split_once('\t').unwrap();
        let b = hex::decode(hx).unwrap();
        let r: Result<(Vec<u8>, String), String> = match kind {
            "header" => quorum_rlp::decode::<Header>(&b).map(|h| (quorum_rlp::encode(&h), hex::encode(h.hash().as_bytes()))).map_err(|e| e.to_string()),
            "body" => quorum_rlp::decode::<Body>(&b).map(|x| (quorum_rlp::encode(&x), "00".repeat(32))).map_err(|e| e.to_string()),
            "block" => quorum_rlp::decode::<Block>(&b).map(|x| (quorum_rlp::encode(&x), hex::encode(x.hash().as_bytes()))).map_err(|e| e.to_string()),
            "tx" => quorum_rlp::decode::<Transaction>(&b).map(|x| (quorum_rlp::encode(&x), hex::encode(x.hash().as_bytes()))).map_err(|e| e.to_string()),
            "txbin" => Transaction::unmarshal_binary(&b).map(|x| (x.marshal_binary(), hex::encode(x.hash().as_bytes()))).map_err(|e| e.to_string()),
            "receipt" => quorum_rlp::decode::<Receipt>(&b).map(|x| (quorum_rlp::encode(&x), "00".repeat(32))).map_err(|e| e.to_string()),
            "rstore" => quorum_rlp::decode::<ReceiptForStorage>(&b).map(|x| (quorum_rlp::encode(&x), "00".repeat(32))).map_err(|e| e.to_string()),
            _ => Err("unknown kind".into()),
        };
        match r {
            Ok((re, h)) => writeln!(w, "{}\t{kind}\tok\t{}\t{h}", i + 1, hex::encode(Sha256::digest(&re))).unwrap(),
            Err(e) => writeln!(w, "{}\t{kind}\terr\t{e}", i + 1).unwrap(),
        }
    }
    w.flush().unwrap();
}
