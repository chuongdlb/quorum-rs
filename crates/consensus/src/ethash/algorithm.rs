//! Port of `consensus/ethash/algorithm.go`: the ethash cache and dataset generation and the
//! hashimoto light/full verification functions. Cache and dataset words are `u32` in machine
//! byte order, exactly as Go keeps (and dumps to disk) them.

use super::sizes::{CACHE_SIZES, DATASET_SIZES, MAX_EPOCH};
use keccak_asm::Digest;
use quorum_p2p::log;
use std::time::{Duration, Instant};

pub const DATASET_INIT_BYTES: u64 = 1 << 30; // Bytes in dataset at genesis
pub const DATASET_GROWTH_BYTES: u64 = 1 << 23; // Dataset growth per epoch
pub const CACHE_INIT_BYTES: u64 = 1 << 24; // Bytes in cache at genesis
pub const CACHE_GROWTH_BYTES: u64 = 1 << 17; // Cache growth per epoch
pub const EPOCH_LENGTH: u64 = 30000; // Blocks per epoch
pub const MIX_BYTES: u64 = 128; // Width of mix
pub const HASH_BYTES: u64 = 64; // Hash length in bytes
pub const HASH_WORDS: usize = 16; // Number of 32 bit ints in a hash
pub const DATASET_PARENTS: u32 = 256; // Number of parents of each dataset element
pub const CACHE_ROUNDS: usize = 3; // Number of rounds in cache production
pub const LOOP_ACCESSES: usize = 64; // Number of accesses in hashimoto loop

/// Deterministic primality test for u64 (Go uses `big.Int.ProbablyPrime(1)`, "always accurate
/// for n < 2^64").
fn is_prime(n: u64) -> bool {
    if n < 2 {
        return false;
    }
    for p in [2u64, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37] {
        if n % p == 0 {
            return n == p;
        }
    }
    let mulmod = |a: u64, b: u64, m: u64| ((a as u128 * b as u128) % m as u128) as u64;
    let powmod = |mut b: u64, mut e: u64, m: u64| {
        let mut r = 1u64;
        b %= m;
        while e > 0 {
            if e & 1 == 1 {
                r = mulmod(r, b, m);
            }
            b = mulmod(b, b, m);
            e >>= 1;
        }
        r
    };
    let mut d = n - 1;
    let mut s = 0;
    while d % 2 == 0 {
        d /= 2;
        s += 1;
    }
    'witness: for a in [2u64, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37] {
        let mut x = powmod(a, d, n);
        if x == 1 || x == n - 1 {
            continue;
        }
        for _ in 0..s - 1 {
            x = mulmod(x, x, n);
            if x == n - 1 {
                continue 'witness;
            }
        }
        return false;
    }
    true
}

/// `cacheSize` returns the size of the ethash verification cache that belongs to a certain
/// block number.
pub fn cache_size(block: u64) -> u64 {
    let epoch = (block / EPOCH_LENGTH) as usize;
    if epoch < MAX_EPOCH {
        return CACHE_SIZES[epoch];
    }
    calc_cache_size(epoch)
}

/// `calcCacheSize` calculates the cache size for epoch. The cache size grows linearly,
/// however, we always take the highest prime below the linearly growing threshold in order to
/// reduce the risk of accidental regularities leading to cyclic behavior.
pub fn calc_cache_size(epoch: usize) -> u64 {
    let mut size = CACHE_INIT_BYTES + CACHE_GROWTH_BYTES * epoch as u64 - HASH_BYTES;
    while !is_prime(size / HASH_BYTES) {
        size -= 2 * HASH_BYTES;
    }
    size
}

/// `datasetSize` returns the size of the ethash mining dataset that belongs to a certain
/// block number.
pub fn dataset_size(block: u64) -> u64 {
    let epoch = (block / EPOCH_LENGTH) as usize;
    if epoch < MAX_EPOCH {
        return DATASET_SIZES[epoch];
    }
    calc_dataset_size(epoch)
}

/// `calcDatasetSize` calculates the dataset size for epoch.
pub fn calc_dataset_size(epoch: usize) -> u64 {
    let mut size = DATASET_INIT_BYTES + DATASET_GROWTH_BYTES * epoch as u64 - MIX_BYTES;
    while !is_prime(size / MIX_BYTES) {
        size -= 2 * MIX_BYTES;
    }
    size
}

/// A repetitive Keccak-512 (Go `makeHasher(sha3.NewLegacyKeccak512())`). Not thread safe.
pub struct Hasher512(keccak_asm::Keccak512);

impl Hasher512 {
    pub fn new() -> Hasher512 {
        Hasher512(keccak_asm::Keccak512::new())
    }

    pub fn sum(&mut self, data: &[u8]) -> [u8; 64] {
        self.0.update(data);
        let mut out = [0u8; 64];
        self.0.finalize_into_reset((&mut out).into());
        out
    }
}

impl Default for Hasher512 {
    fn default() -> Self {
        Self::new()
    }
}

fn keccak256_into(data: &[u8]) -> [u8; 32] {
    let mut h = keccak_asm::Keccak256::new();
    h.update(data);
    h.finalize().into()
}

/// `seedHash` is the seed to use for generating a verification cache and the mining dataset.
pub fn seed_hash(block: u64) -> Vec<u8> {
    let mut seed = [0u8; 32];
    if block < EPOCH_LENGTH {
        return seed.to_vec();
    }
    for _ in 0..block / EPOCH_LENGTH {
        seed = keccak256_into(&seed);
    }
    seed.to_vec()
}

/// A byte view of a `u32` slice (machine byte order, as Go's `reflect.SliceHeader` cast).
fn as_bytes_mut(w: &mut [u32]) -> &mut [u8] {
    // SAFETY: u32 has no padding and any byte pattern is valid; the length is scaled.
    unsafe { std::slice::from_raw_parts_mut(w.as_mut_ptr() as *mut u8, w.len() * 4) }
}

fn pretty(d: Duration) -> String {
    // common.PrettyDuration: three significant digits
    let s = format!("{:?}", d);
    s
}

/// `generateCache` creates a verification cache of a given size for an input seed. The cache
/// production process involves first sequentially filling up 32 MB of memory, then performing
/// two passes of Sergio Demian Lerner's RandMemoHash algorithm from Strict Memory Hard
/// Hashing Functions (2014). The output is a set of 524288 64-byte values. This function
/// places the result into dest in machine byte order.
pub fn generate_cache(dest: &mut [u32], epoch: u64, seed: &[u8]) {
    let start = Instant::now();
    let cache = as_bytes_mut(dest);

    // Calculate the number of theoretical rows (we'll store in one buffer nonetheless)
    let size = cache.len() as u64;
    let rows = (size / HASH_BYTES) as usize;

    let mut keccak512 = Hasher512::new();
    let mut last_report = start;
    let mut progress: u64 = 0;
    let report = |progress: u64, last: &mut Instant| {
        if last.elapsed() > Duration::from_secs(3) {
            *last = Instant::now();
            log::info(
                "Generating ethash verification cache",
                &[
                    ("epoch", epoch.to_string()),
                    ("percentage", (progress * 100 / rows as u64 / (CACHE_ROUNDS as u64 + 1)).to_string()),
                    ("elapsed", pretty(start.elapsed())),
                ],
            );
        }
    };

    // Sequentially produce the initial dataset
    let first = keccak512.sum(seed);
    cache[..64].copy_from_slice(&first);
    let mut offset = HASH_BYTES as usize;
    while (offset as u64) < size {
        let h = keccak512.sum(&cache[offset - 64..offset]);
        cache[offset..offset + 64].copy_from_slice(&h);
        progress += 1;
        if progress & 0xffff == 0 {
            report(progress, &mut last_report);
        }
        offset += HASH_BYTES as usize;
    }
    // Use a low-round version of randmemohash
    let mut temp = [0u8; 64];
    for _ in 0..CACHE_ROUNDS {
        for j in 0..rows {
            let src_off = ((j + rows - 1) % rows) * 64;
            let dst_off = j * 64;
            let xor_off = ((u32::from_le_bytes(cache[dst_off..dst_off + 4].try_into().unwrap()) % rows as u32) as usize) * 64;
            for k in 0..64 {
                temp[k] = cache[src_off + k] ^ cache[xor_off + k];
            }
            let h = keccak512.sum(&temp);
            cache[dst_off..dst_off + 64].copy_from_slice(&h);

            progress += 1;
            if progress & 0xffff == 0 {
                report(progress, &mut last_report);
            }
        }
    }
    // Swap the byte order on big endian systems and return
    if !is_little_endian() {
        swap(cache);
    }
    let elapsed = start.elapsed();
    let ctx = [("epoch", epoch.to_string()), ("elapsed", pretty(elapsed))];
    if elapsed > Duration::from_secs(3) {
        log::info("Generated ethash verification cache", &ctx);
    } else {
        log::debug("Generated ethash verification cache", &ctx);
    }
}

/// `isLittleEndian` returns whether the local system is running in little or big endian byte
/// order.
pub fn is_little_endian() -> bool {
    cfg!(target_endian = "little")
}

/// `swap` changes the byte order of the buffer assuming a uint32 representation.
pub fn swap(buffer: &mut [u8]) {
    for c in buffer.chunks_exact_mut(4) {
        let v = u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
        c.copy_from_slice(&v.to_be_bytes());
    }
}

/// `fnv` is an algorithm inspired by the FNV hash, which in some cases is used as a
/// non-associative substitute for XOR. Note that we multiply the prime with the full 32-bit
/// input, in contrast with the FNV-1 spec which multiplies the prime with one byte (octet) in
/// turn.
#[inline(always)]
pub fn fnv(a: u32, b: u32) -> u32 {
    a.wrapping_mul(0x01000193) ^ b
}

/// `fnvHash` mixes in data into mix using the ethash fnv method.
#[inline(always)]
fn fnv_hash(mix: &mut [u32], data: &[u32]) {
    for i in 0..mix.len() {
        mix[i] = mix[i].wrapping_mul(0x01000193) ^ data[i];
    }
}

/// `generateDatasetItem` combines data from 256 pseudorandomly selected cache nodes, and
/// hashes that to compute a single dataset node.
pub fn generate_dataset_item(cache: &[u32], index: u32, keccak512: &mut Hasher512) -> [u8; 64] {
    // Calculate the number of theoretical rows (we use one buffer nonetheless)
    let rows = (cache.len() / HASH_WORDS) as u32;

    // Initialize the mix
    let mut mix = [0u8; 64];
    let base = ((index % rows) as usize) * HASH_WORDS;
    mix[0..4].copy_from_slice(&(cache[base] ^ index).to_le_bytes());
    for i in 1..HASH_WORDS {
        mix[i * 4..i * 4 + 4].copy_from_slice(&cache[base + i].to_le_bytes());
    }
    mix = keccak512.sum(&mix);

    // Convert the mix to uint32s to avoid constant bit shifting
    let mut int_mix = [0u32; HASH_WORDS];
    for i in 0..HASH_WORDS {
        int_mix[i] = u32::from_le_bytes(mix[i * 4..i * 4 + 4].try_into().unwrap());
    }
    // fnv it with a lot of random cache nodes based on index
    for i in 0..DATASET_PARENTS {
        let parent = fnv(index ^ i, int_mix[(i % 16) as usize]) % rows;
        let p = parent as usize * HASH_WORDS;
        fnv_hash(&mut int_mix, &cache[p..p + HASH_WORDS]);
    }
    // Flatten the uint32 mix into a binary one and return
    for (i, val) in int_mix.iter().enumerate() {
        mix[i * 4..i * 4 + 4].copy_from_slice(&val.to_le_bytes());
    }
    keccak512.sum(&mix)
}

/// `generateDataset` generates the entire ethash dataset for mining. This function places the
/// result into dest in machine byte order.
pub fn generate_dataset(dest: &mut [u32], epoch: u64, cache: &[u32]) {
    let start = Instant::now();
    let swapped = !is_little_endian();
    let dataset = as_bytes_mut(dest);

    // Generate the dataset on many threads since it takes a while
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as u64;
    let size = dataset.len() as u64;
    let progress = std::sync::atomic::AtomicU64::new(0);
    let base = dataset.as_mut_ptr() as usize;
    let percent = (size / HASH_BYTES / 100).max(1);

    std::thread::scope(|scope| {
        for id in 0..threads {
            let progress = &progress;
            scope.spawn(move || {
                // Create a hasher to reuse between invocations
                let mut keccak512 = Hasher512::new();

                // Calculate the data segment this thread should generate
                let batch = (size + HASH_BYTES * threads - 1) / (HASH_BYTES * threads);
                let first = id * batch;
                let mut limit = first + batch;
                if limit > size / HASH_BYTES {
                    limit = size / HASH_BYTES;
                }
                // Calculate the dataset segment
                for index in first..limit {
                    let mut item = generate_dataset_item(cache, index as u32, &mut keccak512);
                    if swapped {
                        swap(&mut item);
                    }
                    // SAFETY: every thread writes a disjoint 64-byte item of the dataset buffer
                    // that outlives the scope.
                    unsafe {
                        std::ptr::copy_nonoverlapping(item.as_ptr(), (base + (index * HASH_BYTES) as usize) as *mut u8, 64);
                    }
                    let status = progress.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                    if status % percent == 0 && start.elapsed() > Duration::from_secs(3) {
                        log::info(
                            "Generating DAG in progress",
                            &[
                                ("epoch", epoch.to_string()),
                                ("percentage", (status * 100 / (size / HASH_BYTES)).to_string()),
                                ("elapsed", pretty(start.elapsed())),
                            ],
                        );
                    }
                }
            });
        }
    });
    let elapsed = start.elapsed();
    let ctx = [("epoch", epoch.to_string()), ("elapsed", pretty(elapsed))];
    if elapsed > Duration::from_secs(3) {
        log::info("Generated ethash verification cache", &ctx);
    } else {
        log::debug("Generated ethash verification cache", &ctx);
    }
}

/// `hashimoto` aggregates data from the full dataset in order to produce our final value for
/// a particular header hash and nonce. `lookup(index, out)` fills the 16 words of the
/// requested 64-byte dataset item.
pub fn hashimoto(hash: &[u8], nonce: u64, size: u64, mut lookup: impl FnMut(u32, &mut [u32])) -> ([u8; 32], [u8; 32]) {
    // Calculate the number of theoretical rows (we use one buffer nonetheless)
    let rows = (size / MIX_BYTES) as u32;

    // Combine header+nonce into a 64 byte seed
    let mut seed40 = [0u8; 40];
    seed40[..hash.len().min(32)].copy_from_slice(&hash[..hash.len().min(32)]);
    seed40[32..].copy_from_slice(&nonce.to_le_bytes());

    let mut k512 = keccak_asm::Keccak512::new();
    k512.update(seed40);
    let mut seed = [0u8; 64];
    k512.finalize_into((&mut seed).into());
    let seed_head = u32::from_le_bytes(seed[0..4].try_into().unwrap());

    // Start the mix with replicated seed
    let mut mix = [0u32; (MIX_BYTES / 4) as usize];
    for i in 0..mix.len() {
        let o = (i % 16) * 4;
        mix[i] = u32::from_le_bytes(seed[o..o + 4].try_into().unwrap());
    }
    // Mix in random dataset nodes
    let mut temp = [0u32; (MIX_BYTES / 4) as usize];

    for i in 0..LOOP_ACCESSES {
        let parent = fnv(i as u32 ^ seed_head, mix[i % mix.len()]) % rows;
        for j in 0..(MIX_BYTES / HASH_BYTES) as u32 {
            let o = j as usize * HASH_WORDS;
            lookup(2 * parent + j, &mut temp[o..o + HASH_WORDS]);
        }
        fnv_hash(&mut mix, &temp);
    }
    // Compress mix
    let mut i = 0;
    while i < mix.len() {
        mix[i / 4] = fnv(fnv(fnv(mix[i], mix[i + 1]), mix[i + 2]), mix[i + 3]);
        i += 4;
    }
    let mix = &mix[..mix.len() / 4];

    let mut digest = [0u8; 32];
    for (i, val) in mix.iter().enumerate() {
        digest[i * 4..i * 4 + 4].copy_from_slice(&val.to_le_bytes());
    }
    let mut buf = [0u8; 96];
    buf[..64].copy_from_slice(&seed);
    buf[64..].copy_from_slice(&digest);
    (digest, keccak256_into(&buf))
}

/// `hashimotoLight` aggregates data from the full dataset (using only a small in-memory
/// cache) in order to produce our final value for a particular header hash and nonce.
pub fn hashimoto_light(size: u64, cache: &[u32], hash: &[u8], nonce: u64) -> ([u8; 32], [u8; 32]) {
    let mut keccak512 = Hasher512::new();
    hashimoto(hash, nonce, size, |index, out| {
        let raw = generate_dataset_item(cache, index, &mut keccak512);
        for i in 0..out.len() {
            out[i] = u32::from_le_bytes(raw[i * 4..i * 4 + 4].try_into().unwrap());
        }
    })
}

/// `hashimotoFull` aggregates data from the full dataset (using the full in-memory dataset)
/// in order to produce our final value for a particular header hash and nonce.
pub fn hashimoto_full(dataset: &[u32], hash: &[u8], nonce: u64) -> ([u8; 32], [u8; 32]) {
    hashimoto(hash, nonce, dataset.len() as u64 * 4, |index, out| {
        let offset = index as usize * HASH_WORDS;
        out.copy_from_slice(&dataset[offset..offset + HASH_WORDS]);
    })
}
