fn main() {
    let mut buf = [0u8; 32];
    let t = std::time::Instant::now();
    for _ in 0..3_000_000 {
        buf = quorum_common::keccak256(&buf).0;
    }
    println!("rust keccak ns/op {} {}", t.elapsed().as_nanos() as f64 / 3e6, buf[0]);
}
