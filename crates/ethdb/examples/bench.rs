//! CPU / RSS comparison workload mirroring the Go oracle's `bench-write` / `bench-read`.
//! usage: bench <write|read> <dir> <n>
use quorum_ethdb::leveldb::LevelDb;
use quorum_ethdb::{Batch, Batcher, DbIterator, Iteratee, KeyValueReader, KeyValueWriter, IDEAL_BATCH_SIZE as _};
use tiny_keccak::{Hasher, Keccak};

fn value(i: usize, size: usize) -> Vec<u8> {
    let mut k = Keccak::v256();
    k.update(format!("k{i}").as_bytes());
    let mut h = [0u8; 32];
    k.finalize(&mut h);
    let mut v = Vec::with_capacity(size + 16);
    while v.len() < size {
        v.extend_from_slice(&h[..16]);
    }
    v.truncate(size);
    v
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (mode, dir, n) = (&args[1], &args[2], args[3].parse::<usize>().unwrap());
    let db = LevelDb::new(dir, 512, 512, "", false).unwrap();
    if mode == "write" {
        let b = db.new_batch();
        for i in 0..n {
            b.put(format!("k{i:08}").as_bytes(), &value(i, 100)).unwrap();
            if b.value_size() > 100 * 1024 {
                b.write().unwrap();
                b.reset();
            }
        }
        b.write().unwrap();
    } else {
        let mut it = db.new_iterator(&[], &[]);
        let mut cnt = 0;
        while it.next() {
            let got = db.get(it.key()).unwrap();
            assert_eq!(got.len(), it.value().len());
            let mut absent = b"absent-".to_vec();
            absent.extend_from_slice(it.key());
            assert!(!db.has(&absent).unwrap());
            cnt += 1;
        }
        it.release();
        println!("{cnt}");
    }
    quorum_ethdb::Closer::close(&db).unwrap();
}
