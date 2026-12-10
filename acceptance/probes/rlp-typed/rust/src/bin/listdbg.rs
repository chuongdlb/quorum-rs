use quorum_types::{ReceiptForStorage, Transaction};
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let b = hex::decode(&a[2]).unwrap();
    let mut s: &[u8] = &b;
    match a[1].as_str() {
        "txs" => match quorum_rlp::decode_vec::<Transaction>(&mut s) {
            Ok(v) => println!("ok {} elements", v.len()),
            Err(e) => println!("err {e}"),
        },
        _ => match quorum_rlp::decode_vec::<ReceiptForStorage>(&mut s) {
            Ok(v) => println!("ok {} elements", v.len()),
            Err(e) => println!("err {e}"),
        },
    }
}
