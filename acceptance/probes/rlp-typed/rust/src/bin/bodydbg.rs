use quorum_types::Body;
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let b = hex::decode(&a[1]).unwrap();
    let body: Body = quorum_rlp::decode(&b).unwrap();
    println!("txs={} uncles={}", body.transactions.len(), body.uncles.len());
    for t in &body.transactions {
        println!("nonce={} gas={} value={} data={} v={:?} hash={:?} reenc={}", t.nonce(), t.gas(), t.value(), hex::encode(t.data()), t.raw_signature_values(), t.hash(), hex::encode(quorum_rlp::encode(&**t)));
    }
}
