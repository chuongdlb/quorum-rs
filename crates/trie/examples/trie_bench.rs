//! CPU / RSS comparison workload mirroring `tests/oracle/bench/main.go`.
//! usage: bench <n>
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::Arc;

/// Counts live heap bytes and the peak (reported with BENCH_PHASES=1).
struct Counting;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static ALLOCS: AtomicUsize = AtomicUsize::new(0);
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = System.alloc(l);
        if !p.is_null() {
            let live = LIVE.fetch_add(l.size(), Relaxed) + l.size();
            PEAK.fetch_max(live, Relaxed);
            ALLOCS.fetch_add(1, Relaxed);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size(), Relaxed);
        System.dealloc(p, l)
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        let q = System.realloc(p, l, new);
        if !q.is_null() {
            if new >= l.size() {
                let live = LIVE.fetch_add(new - l.size(), Relaxed) + new - l.size();
                PEAK.fetch_max(live, Relaxed);
            } else {
                LIVE.fetch_sub(l.size() - new, Relaxed);
            }
            ALLOCS.fetch_add(1, Relaxed);
        }
        q
    }
}
#[cfg_attr(feature = "count-alloc", global_allocator)]
static A: Counting = Counting;
#[cfg(all(feature = "mimalloc", not(feature = "count-alloc")))]
#[global_allocator]
static M: mimalloc::MiMalloc = mimalloc::MiMalloc;

use quorum_common::{keccak256, Hash};
use quorum_ethdb::memorydb::MemoryDb;
use quorum_trie::{Database, Iterator, Trie};
use tiny_keccak::{Hasher, Keccak};

fn key(i: u64) -> Vec<u8> {
    keccak256(&i.to_be_bytes()).0.to_vec()
}

fn value(i: u64) -> Vec<u8> {
    let h = keccak256(&[&i.to_be_bytes()[..], b"v"].concat()).0;
    let mut v = Vec::with_capacity(72);
    while v.len() < 70 {
        v.extend_from_slice(&h);
    }
    v.truncate(70);
    v
}

fn lap(t: &mut std::time::Instant, what: &str) {
    if std::env::var("BENCH_PHASES").is_ok() {
        let rss = std::process::Command::new("ps").args(["-o", "rss=", "-p", &std::process::id().to_string()]).output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
        eprintln!("{what:>10}: {:?}  rss={rss}KB  live={}MB peak={}MB allocs={}", t.elapsed(), LIVE.load(Relaxed) >> 20, PEAK.load(Relaxed) >> 20, ALLOCS.load(Relaxed));
    }
    *t = std::time::Instant::now();
}

fn main() {
    let mut t = std::time::Instant::now();
    let n: u64 = std::env::args().nth(1).unwrap().parse().unwrap();
    let disk = Arc::new(MemoryDb::new());
    let db = Database::new(disk.clone());
    let mut tr = Trie::new(Hash::ZERO, db.clone()).unwrap();
    for i in 0..n {
        tr.update(&key(i), &value(i));
    }
    lap(&mut t, "insert");
    let root = tr.hash();
    lap(&mut t, "hash");
    let croot = tr.commit(None);
    assert_eq!(root, croot);
    lap(&mut t, "commit");
    // Move everything to the "disk"
    db.commit(root, false, None).unwrap();
    lap(&mut t, "dbcommit");
    // Reload the trie from disk and read random keys
    let db2 = Database::new(disk.clone());
    let mut tr2 = Trie::new(root, db2).unwrap();
    let mut sum = Keccak::v256();
    for i in 0..n / 4 {
        let k = (i.wrapping_mul(2654435761)) % n;
        let v = tr2.get(&key(k)).unwrap_or_default();
        sum.update(&v);
    }
    lap(&mut t, "reads");
    // Iterate all leaves
    let mut it = Iterator::new(tr2.node_iterator(&[]));
    let mut cnt = 0;
    while it.next() {
        sum.update(&it.key[..4]);
        cnt += 1;
    }
    lap(&mut t, "iterate");
    // Proofs
    let mut proofs = 0;
    for i in 0..n / 50 {
        let p = MemoryDb::new();
        tr2.prove(&key((i * 7919) % n), 0, &p).unwrap();
        proofs += p.len();
    }
    lap(&mut t, "proofs");
    // Updates on top of the reloaded trie followed by commit
    for i in 0..n / 10 {
        tr2.update(&key(i), &value(i + n));
    }
    lap(&mut t, "update");
    let root2 = tr2.commit(None);
    lap(&mut t, "commit2");
    let mut out = [0u8; 32];
    sum.finalize(&mut out);
    println!("{} {} {} {} {}", hex::encode(root.0), hex::encode(root2.0), cnt, proofs, hex::encode(out));
}
