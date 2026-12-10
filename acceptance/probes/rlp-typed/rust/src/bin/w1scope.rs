//! Audit 1 W-1 scope check, Rust side: decodes the lists of `zzauditorw1` output.
use quorum_types::{AccessTuple, Header, Log, Transaction};
use std::io::BufRead;
fn r<T>(x: quorum_rlp::Result<Vec<T>>) -> String {
    match x {
        Ok(v) => format!("ok ({} elements)", v.len()),
        Err(e) => format!("err {e}"),
    }
}
fn main() {
    for l in std::io::stdin().lock().lines() {
        let l = l.unwrap();
        let f: Vec<&str> = l.split('\t').collect();
        let b = hex::decode(f[1]).unwrap();
        let mut s: &[u8] = &b;
        let out = match f[0] {
            "txs" => r(quorum_rlp::decode_vec::<Transaction>(&mut s)),
            "headers" => r(quorum_rlp::decode_vec::<Header>(&mut s)),
            "logs" => r(quorum_rlp::decode_vec::<Log>(&mut s)),
            _ => r(quorum_rlp::decode_vec::<AccessTuple>(&mut s)),
        };
        println!("{}\tgo: {}\trust: {}", f[0], f[2], out);
    }
}
