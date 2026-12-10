//! Port of `github.com/VictoriaMetrics/fastcache` v1.5.7 (the clean node cache of the Go trie
//! database): the in-memory structure (512 buckets, 64KB chunk ring buffers, generation
//! counters, `xxhash` bucket selection) and, byte for byte, its on-disk journal format
//! (`metadata.bin` + snappy framed `data.N.bin` files, `SaveToFileConcurrent`,
//! `LoadFromFileOrNew`) so that a cache journal written by Go loads here and vice versa.
//!
//! Not ported: the `*Big` methods, `Stats`/`UpdateStats` and the `Reset` entry point (no caller
//! in the trie package); `bucket.getCalls`-style counters are not kept.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::RwLock;

pub const BUCKETS_COUNT: usize = 512;
pub const CHUNK_SIZE: usize = 64 * 1024;
const BUCKET_SIZE_BITS: u32 = 40;
const GEN_SIZE_BITS: u32 = 64 - BUCKET_SIZE_BITS;
const MAX_GEN: u64 = (1 << GEN_SIZE_BITS) - 1;
const MAX_BUCKET_SIZE: u64 = 1 << BUCKET_SIZE_BITS;

// ---------------------------------------------------------------------------------------------
// xxhash64 (github.com/cespare/xxhash/v2 `Sum64`, seed 0)

const P1: u64 = 11400714785074694791;
const P2: u64 = 14029467366897019727;
const P3: u64 = 1609587929392839161;
const P4: u64 = 9650029242287828579;
const P5: u64 = 2870177450012600261;

fn round(acc: u64, input: u64) -> u64 {
    acc.wrapping_add(input.wrapping_mul(P2)).rotate_left(31).wrapping_mul(P1)
}

fn merge_round(acc: u64, val: u64) -> u64 {
    (acc ^ round(0, val)).wrapping_mul(P1).wrapping_add(P4)
}

fn u64le(b: &[u8]) -> u64 {
    u64::from_le_bytes(b[..8].try_into().unwrap())
}

/// xxhash64 of `b` with seed 0.
pub fn xxhash64(b: &[u8]) -> u64 {
    let n = b.len();
    let mut p = b;
    let mut h;
    if n >= 32 {
        let mut v1 = P1.wrapping_add(P2);
        let mut v2 = P2;
        let mut v3 = 0u64;
        let mut v4 = 0u64.wrapping_sub(P1);
        while p.len() >= 32 {
            v1 = round(v1, u64le(&p[0..]));
            v2 = round(v2, u64le(&p[8..]));
            v3 = round(v3, u64le(&p[16..]));
            v4 = round(v4, u64le(&p[24..]));
            p = &p[32..];
        }
        h = v1.rotate_left(1).wrapping_add(v2.rotate_left(7)).wrapping_add(v3.rotate_left(12)).wrapping_add(v4.rotate_left(18));
        h = merge_round(h, v1);
        h = merge_round(h, v2);
        h = merge_round(h, v3);
        h = merge_round(h, v4);
    } else {
        h = P5;
    }
    h = h.wrapping_add(n as u64);
    while p.len() >= 8 {
        h ^= round(0, u64le(p));
        h = h.rotate_left(27).wrapping_mul(P1).wrapping_add(P4);
        p = &p[8..];
    }
    if p.len() >= 4 {
        h ^= (u32::from_le_bytes(p[..4].try_into().unwrap()) as u64).wrapping_mul(P1);
        h = h.rotate_left(23).wrapping_mul(P2).wrapping_add(P3);
        p = &p[4..];
    }
    for &c in p {
        h ^= (c as u64).wrapping_mul(P5);
        h = h.rotate_left(11).wrapping_mul(P1);
    }
    h ^= h >> 33;
    h = h.wrapping_mul(P2);
    h ^= h >> 29;
    h = h.wrapping_mul(P3);
    h ^= h >> 32;
    h
}

// ---------------------------------------------------------------------------------------------

/// The map keys are already hashes.
#[derive(Default, Clone, Copy)]
struct IdHasher(u64);

impl Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, _: &[u8]) {
        unreachable!("only u64 keys")
    }
    fn write_u64(&mut self, v: u64) {
        self.0 = v;
    }
}

type IdMap = HashMap<u64, u64, BuildHasherDefault<IdHasher>>;

/// Backing store of a chunk: 64KB of lazily committed memory.
///
/// Go's fastcache takes its chunks from anonymous `mmap`ed blocks of 1024 chunks (`getChunk`), so
/// a chunk only costs the pages that were written. A zeroed heap allocation of 64KB would touch
/// the whole chunk at once, and the 512 buckets of a cache would hold 32MB resident as soon as
/// every bucket had seen one entry; chunks are therefore carved out of `mmap`ed blocks here too,
/// and returned to a free list (like Go's `putChunk`) when dropped.
struct ChunkBuf(std::ptr::NonNull<[u8; CHUNK_SIZE]>);

// The buffer is exclusively owned by one `Chunk`.
unsafe impl Send for ChunkBuf {}
unsafe impl Sync for ChunkBuf {}

/// Chunks per `mmap`ed block (Go `chunksPerAlloc`).
const CHUNKS_PER_ALLOC: usize = 1024;

struct FreeChunks(Vec<usize>);

static FREE_CHUNKS: std::sync::Mutex<FreeChunks> = std::sync::Mutex::new(FreeChunks(Vec::new()));

impl ChunkBuf {
    fn new() -> ChunkBuf {
        let mut free = FREE_CHUNKS.lock().unwrap();
        if free.0.is_empty() {
            let size = CHUNK_SIZE * CHUNKS_PER_ALLOC;
            let p = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    size,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_ANON | libc::MAP_PRIVATE,
                    -1,
                    0,
                )
            };
            if p == libc::MAP_FAILED {
                // no address space for a block: a single zeroed chunk from the heap, never recycled
                drop(free);
                let b: Box<[u8; CHUNK_SIZE]> = vec![0u8; CHUNK_SIZE].into_boxed_slice().try_into().unwrap();
                return ChunkBuf(std::ptr::NonNull::new(Box::into_raw(b)).unwrap());
            }
            let base = p as usize;
            // handed out in address order
            free.0.extend((0..CHUNKS_PER_ALLOC).rev().map(|i| base + i * CHUNK_SIZE));
        }
        let addr = free.0.pop().unwrap();
        ChunkBuf(std::ptr::NonNull::new(addr as *mut [u8; CHUNK_SIZE]).unwrap())
    }
}

impl Drop for ChunkBuf {
    fn drop(&mut self) {
        // Chunks live in `mmap`ed blocks that are never unmapped (the free list owns them).
        FREE_CHUNKS.lock().unwrap().0.push(self.0.as_ptr() as usize);
    }
}

impl std::ops::Deref for ChunkBuf {
    type Target = [u8; CHUNK_SIZE];
    fn deref(&self) -> &[u8; CHUNK_SIZE] {
        unsafe { self.0.as_ref() }
    }
}

impl std::ops::DerefMut for ChunkBuf {
    fn deref_mut(&mut self) -> &mut [u8; CHUNK_SIZE] {
        unsafe { self.0.as_mut() }
    }
}

/// A 64KB chunk. Go keeps it as a slice whose capacity is the chunk size and whose length is the
/// number of bytes written; reads slice up to the capacity, hence the separate `len`.
struct Chunk {
    data: ChunkBuf,
    len: usize,
}

impl Chunk {
    fn new() -> Chunk {
        Chunk { data: ChunkBuf::new(), len: 0 }
    }
}

struct Bucket {
    /// ring buffer with encoded (k, v) pairs (`None` is a nil chunk)
    chunks: Vec<Option<Chunk>>,
    /// maps hash(k) to idx of (k, v) pair in chunks
    m: IdMap,
    /// points to chunks for writing the next (k, v) pair
    idx: u64,
    /// the generation of chunks
    gen: u64,
}

impl Bucket {
    fn init(max_bytes: u64) -> Bucket {
        assert!(max_bytes != 0, "maxBytes cannot be zero");
        assert!(max_bytes < MAX_BUCKET_SIZE, "too big maxBytes={max_bytes}");
        let max_chunks = (max_bytes + CHUNK_SIZE as u64 - 1) / CHUNK_SIZE as u64;
        Bucket { chunks: (0..max_chunks).map(|_| None).collect(), m: IdMap::default(), idx: 0, gen: 1 }
    }

    fn reset(&mut self) {
        for c in self.chunks.iter_mut() {
            *c = None;
        }
        self.m.clear();
        self.idx = 0;
        self.gen = 1;
    }

    fn clean(&mut self) {
        let b_gen = self.gen & ((1 << GEN_SIZE_BITS) - 1);
        let b_idx = self.idx;
        self.m.retain(|_, v| {
            let gen = *v >> BUCKET_SIZE_BITS;
            let idx = *v & ((1 << BUCKET_SIZE_BITS) - 1);
            (gen == b_gen && idx < b_idx) || (gen + 1 == b_gen && idx >= b_idx) || (gen == MAX_GEN && b_gen == 1 && idx >= b_idx)
        });
    }

    fn set(&mut self, k: &[u8], v: &[u8], h: u64) {
        if k.len() >= (1 << 16) || v.len() >= (1 << 16) {
            // Too big key or value - its length cannot be encoded with 2 bytes.
            return;
        }
        let kv_len_buf = [(k.len() >> 8) as u8, k.len() as u8, (v.len() >> 8) as u8, v.len() as u8];
        let kv_len = (4 + k.len() + v.len()) as u64;
        if kv_len >= CHUNK_SIZE as u64 {
            // Do not store too big keys and values, since they do not fit a chunk.
            return;
        }
        let mut idx = self.idx;
        let mut idx_new = idx + kv_len;
        let mut chunk_idx = idx / CHUNK_SIZE as u64;
        let chunk_idx_new = idx_new / CHUNK_SIZE as u64;
        if chunk_idx_new > chunk_idx {
            if chunk_idx_new >= self.chunks.len() as u64 {
                idx = 0;
                idx_new = kv_len;
                chunk_idx = 0;
                self.gen += 1;
                if self.gen & ((1 << GEN_SIZE_BITS) - 1) == 0 {
                    self.gen += 1;
                }
            } else {
                idx = chunk_idx_new * CHUNK_SIZE as u64;
                idx_new = idx + kv_len;
                chunk_idx = chunk_idx_new;
            }
            if let Some(c) = self.chunks[chunk_idx as usize].as_mut() {
                c.len = 0;
            }
        }
        let chunk = self.chunks[chunk_idx as usize].get_or_insert_with(Chunk::new);
        let mut p = chunk.len;
        chunk.data[p..p + 4].copy_from_slice(&kv_len_buf);
        p += 4;
        chunk.data[p..p + k.len()].copy_from_slice(k);
        p += k.len();
        chunk.data[p..p + v.len()].copy_from_slice(v);
        chunk.len = p + v.len();
        self.m.insert(h, idx | (self.gen << BUCKET_SIZE_BITS));
        self.idx = idx_new;
    }

    fn get(&self, k: &[u8], h: u64) -> Option<&[u8]> {
        let v = *self.m.get(&h)?;
        if v == 0 {
            return None;
        }
        let b_gen = self.gen & ((1 << GEN_SIZE_BITS) - 1);
        let gen = v >> BUCKET_SIZE_BITS;
        let mut idx = v & ((1 << BUCKET_SIZE_BITS) - 1);
        if (gen == b_gen && idx < self.idx) || (gen + 1 == b_gen && idx >= self.idx) || (gen == MAX_GEN && b_gen == 1 && idx >= self.idx) {
            let chunk_idx = idx / CHUNK_SIZE as u64;
            if chunk_idx >= self.chunks.len() as u64 {
                // Corrupted data during the load from file. Just skip it.
                return None;
            }
            // A nil chunk would panic in Go (slice of a nil slice beyond its capacity).
            let chunk = self.chunks[chunk_idx as usize].as_ref()?;
            idx %= CHUNK_SIZE as u64;
            if idx + 4 >= CHUNK_SIZE as u64 {
                return None;
            }
            let i = idx as usize;
            let key_len = ((chunk.data[i] as usize) << 8) | chunk.data[i + 1] as usize;
            let val_len = ((chunk.data[i + 2] as usize) << 8) | chunk.data[i + 3] as usize;
            let i = i + 4;
            if i + key_len + val_len >= CHUNK_SIZE {
                return None;
            }
            if k == &chunk.data[i..i + key_len] {
                let i = i + key_len;
                return Some(&chunk.data[i..i + val_len]);
            }
        }
        None
    }

    fn del(&mut self, h: u64) {
        self.m.remove(&h);
    }

    // ---- file format ------------------------------------------------------------------

    fn save<W: Write>(&mut self, w: &mut W) -> std::io::Result<()> {
        self.clean();
        let chunks_len = self.chunks.iter().take_while(|c| c.is_some()).count();
        w.write_all(&self.idx.to_le_bytes())?;
        w.write_all(&self.gen.to_le_bytes())?;
        w.write_all(&(self.m.len() as u64).to_le_bytes())?;
        for (k, v) in &self.m {
            w.write_all(&k.to_le_bytes())?;
            w.write_all(&v.to_le_bytes())?;
        }
        w.write_all(&(chunks_len as u64).to_le_bytes())?;
        for c in self.chunks.iter().take(chunks_len) {
            w.write_all(&c.as_ref().unwrap().data[..])?;
        }
        Ok(())
    }

    fn load<R: Read>(r: &mut R, max_chunks: u64) -> Result<Bucket, String> {
        if max_chunks == 0 {
            return Err("the number of chunks per bucket cannot be zero".into());
        }
        let b_idx = read_u64(r).map_err(|e| format!("cannot read b.idx: {e}"))?;
        let b_gen = read_u64(r).map_err(|e| format!("cannot read b.gen: {e}"))?;
        let kvs_len = read_u64(r).map_err(|e| format!("cannot read len(b.m): {e}"))?;
        let mut m = IdMap::default();
        for _ in 0..kvs_len {
            let k = read_u64(r).map_err(|e| format!("cannot read b.m: {e}"))?;
            let v = read_u64(r).map_err(|e| format!("cannot read b.m: {e}"))?;
            m.insert(k, v);
        }
        let max_bytes = max_chunks * CHUNK_SIZE as u64;
        if max_bytes >= MAX_BUCKET_SIZE {
            return Err(format!("too big maxBytes={max_bytes}; should be smaller than {MAX_BUCKET_SIZE}"));
        }
        let mut chunks: Vec<Option<Chunk>> = (0..max_chunks).map(|_| None).collect();
        let chunks_len = read_u64(r).map_err(|e| format!("cannot read len(b.chunks): {e}"))?;
        if chunks_len > max_chunks {
            return Err(format!("chunksLen={chunks_len} cannot exceed maxChunks={max_chunks}"));
        }
        let curr_chunk_idx = b_idx / CHUNK_SIZE as u64;
        if curr_chunk_idx > 0 && curr_chunk_idx >= chunks_len {
            return Err(format!("too big bIdx={b_idx}; should be smaller than {}", chunks_len * CHUNK_SIZE as u64));
        }
        for i in 0..chunks_len as usize {
            let mut c = Chunk::new();
            r.read_exact(&mut c.data[..]).map_err(|e| format!("cannot read b.chunks[{i}]: {e}"))?;
            c.len = CHUNK_SIZE;
            chunks[i] = Some(c);
        }
        // Adjust len for the chunk pointed by currChunkIdx.
        if chunks_len > 0 {
            chunks[curr_chunk_idx as usize].as_mut().unwrap().len = (b_idx % CHUNK_SIZE as u64) as usize;
        }
        Ok(Bucket { chunks, m, idx: b_idx, gen: b_gen })
    }
}

fn read_u64<R: Read>(r: &mut R) -> std::io::Result<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

/// Go `fastcache.Cache`: a thread-safe in-memory cache optimized for big number of entries.
pub struct FastCache {
    buckets: Vec<RwLock<Bucket>>,
    set_calls: Vec<std::sync::atomic::AtomicU64>,
}

impl FastCache {
    /// Go `fastcache.New`: a new cache with the given maxBytes capacity in bytes (at least
    /// 32MB because every one of the 512 buckets owns at least one 64KB chunk).
    pub fn new(max_bytes: usize) -> FastCache {
        assert!(max_bytes > 0, "maxBytes must be greater than 0; got {max_bytes}");
        let max_bucket_bytes = ((max_bytes + BUCKETS_COUNT - 1) / BUCKETS_COUNT) as u64;
        FastCache {
            buckets: (0..BUCKETS_COUNT).map(|_| RwLock::new(Bucket::init(max_bucket_bytes))).collect(),
            set_calls: (0..BUCKETS_COUNT).map(|_| Default::default()).collect(),
        }
    }

    /// Go `Set`: stores (k, v) in the cache. The stored entry may be evicted at any time;
    /// entries with summary size of 64KB or more are not stored.
    pub fn set(&self, k: &[u8], v: &[u8]) {
        let h = xxhash64(k);
        let idx = (h % BUCKETS_COUNT as u64) as usize;
        // Go cleans every 2^14th Set of a bucket
        let n = self.set_calls[idx].fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let mut b = self.buckets[idx].write().unwrap();
        if n % (1 << 14) == 0 {
            b.clean();
        }
        b.set(k, v, h);
    }

    /// Go `HasGet`: the value stored under `k`, if any.
    pub fn get(&self, k: &[u8]) -> Option<Vec<u8>> {
        let h = xxhash64(k);
        let idx = (h % BUCKETS_COUNT as u64) as usize;
        self.buckets[idx].read().unwrap().get(k, h).map(|v| v.to_vec())
    }

    /// Go `Has`.
    pub fn has(&self, k: &[u8]) -> bool {
        let h = xxhash64(k);
        let idx = (h % BUCKETS_COUNT as u64) as usize;
        self.buckets[idx].read().unwrap().get(k, h).is_some()
    }

    /// Go `Del`.
    pub fn del(&self, k: &[u8]) {
        let h = xxhash64(k);
        let idx = (h % BUCKETS_COUNT as u64) as usize;
        self.buckets[idx].write().unwrap().del(h);
    }

    /// Go `Reset`: removes all the items from the cache.
    pub fn reset(&self) {
        for b in &self.buckets {
            b.write().unwrap().reset();
        }
    }

    /// Go `SaveToFileConcurrent`: atomically saves the cache to the directory `file_path` using
    /// `concurrency` workers (`<= 0` or more than the available parallelism means all cores).
    pub fn save_to_file_concurrent(&self, file_path: &str, concurrency: usize) -> Result<(), String> {
        let path = Path::new(file_path);
        let dir = match path.parent() {
            Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
            _ => std::path::PathBuf::from("."),
        };
        std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create dir {dir:?}: {e}"))?;
        let tmp = tempdir_in(&dir).map_err(|e| format!("cannot create temporary dir inside {dir:?}: {e}"))?;
        let res = self.save(&tmp, concurrency);
        let res = res.map_err(|e| format!("cannot save cache data to temporary dir {tmp:?}: {e}"));
        if let Err(e) = res {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(e);
        }
        // Remove old filePath contents, since rename may fail if the dir exists.
        if let Err(e) = remove_all(path) {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(format!("cannot remove old contents at {file_path:?}: {e}"));
        }
        if let Err(e) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(format!("cannot move temporary dir {tmp:?} to {file_path:?}: {e}"));
        }
        Ok(())
    }

    fn save(&self, dir: &Path, workers: usize) -> std::io::Result<()> {
        let max_bucket_chunks = self.buckets[0].read().unwrap().chunks.len() as u64;
        std::fs::write(dir.join("metadata.bin"), max_bucket_chunks.to_le_bytes())?;
        let avail = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
        let workers = if workers == 0 || workers > avail { avail } else { workers };
        let next = std::sync::atomic::AtomicUsize::new(0);
        let results: Vec<std::io::Result<()>> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..workers)
                .map(|worker| {
                    let next = &next;
                    s.spawn(move || -> std::io::Result<()> {
                        let f = std::fs::File::create(dir.join(format!("data.{worker}.bin")))?;
                        let mut zw = snap::write::FrameEncoder::new(std::io::BufWriter::new(f));
                        loop {
                            let bucket_num = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            if bucket_num >= BUCKETS_COUNT {
                                break;
                            }
                            zw.write_all(&(bucket_num as u64).to_le_bytes())?;
                            self.buckets[bucket_num].write().unwrap().save(&mut zw)?;
                        }
                        zw.flush()?;
                        zw.into_inner().map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))?.flush()?;
                        Ok(())
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        results.into_iter().collect()
    }

    /// Go `LoadFromFile`/`load`: loads cache data from the directory `file_path`; with
    /// `max_bytes > 0` the stored capacity must match it.
    pub fn load_from_file(file_path: &str, max_bytes: usize) -> Result<FastCache, String> {
        let meta = std::fs::read(Path::new(file_path).join("metadata.bin"))
            .map_err(|e| format!("cannot open \"{file_path}/metadata.bin\": {e}"))?;
        if meta.len() < 8 {
            return Err(format!("cannot read maxBucketChunks from \"{file_path}/metadata.bin\": unexpected EOF"));
        }
        let max_bucket_chunks = u64::from_le_bytes(meta[..8].try_into().unwrap());
        if max_bucket_chunks == 0 {
            return Err(format!("invalid maxBucketChunks=0 read from \"{file_path}/metadata.bin\""));
        }
        if max_bytes > 0 {
            let max_bucket_bytes = ((max_bytes + BUCKETS_COUNT - 1) / BUCKETS_COUNT) as u64;
            let expected = (max_bucket_bytes + CHUNK_SIZE as u64 - 1) / CHUNK_SIZE as u64;
            if max_bucket_chunks != expected {
                return Err(format!(
                    "cache file {file_path} contains maxBytes={max_bytes}; want {}",
                    expected * CHUNK_SIZE as u64 * BUCKETS_COUNT as u64
                ));
            }
        }
        let mut files = vec![];
        for e in std::fs::read_dir(file_path).map_err(|e| format!("cannot open {file_path:?}: {e}"))? {
            let e = e.map_err(|e| format!("cannot read files from {file_path:?}: {e}"))?;
            let name = e.file_name().to_string_lossy().to_string();
            let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if !is_dir && is_data_file(&name) {
                files.push(e.path());
            }
        }
        let slots: Vec<std::sync::Mutex<Option<Bucket>>> = (0..BUCKETS_COUNT).map(|_| std::sync::Mutex::new(None)).collect();
        let results: Vec<Result<(), String>> = std::thread::scope(|s| {
            let hs: Vec<_> = files
                .iter()
                .map(|p| {
                    let slots = &slots;
                    s.spawn(move || load_buckets(slots, p, max_bucket_chunks))
                })
                .collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        for r in results {
            r?;
        }
        // Initialize buckets, which could be missing due to incomplete or corrupted files in the
        // cache.
        let mut buckets = Vec::with_capacity(BUCKETS_COUNT);
        for s in slots {
            let b = s.into_inner().unwrap().unwrap_or_else(|| Bucket {
                chunks: (0..max_bucket_chunks).map(|_| None).collect(),
                m: IdMap::default(),
                idx: 0,
                gen: 0,
            });
            buckets.push(RwLock::new(b));
        }
        Ok(FastCache { buckets, set_calls: (0..BUCKETS_COUNT).map(|_| Default::default()).collect() })
    }

    /// Go `LoadFromFileOrNew`: falls back to a new cache with the given capacity if loading
    /// fails.
    pub fn load_from_file_or_new(file_path: &str, max_bytes: usize) -> FastCache {
        FastCache::load_from_file(file_path, max_bytes).unwrap_or_else(|_| FastCache::new(max_bytes))
    }
}

fn is_data_file(name: &str) -> bool {
    // ^data\.\d+\.bin$
    name.strip_prefix("data.")
        .and_then(|r| r.strip_suffix(".bin"))
        .map_or(false, |d| !d.is_empty() && d.bytes().all(|c| c.is_ascii_digit()))
}

fn load_buckets(slots: &[std::sync::Mutex<Option<Bucket>>], path: &Path, max_chunks: u64) -> Result<(), String> {
    let f = std::fs::File::open(path).map_err(|e| format!("cannot open {path:?}: {e}"))?;
    let mut zr = snap::read::FrameDecoder::new(std::io::BufReader::new(f));
    loop {
        let mut nb = [0u8; 8];
        match zr.read(&mut nb[..1]) {
            Ok(0) => return Ok(()), // reached the end of file
            Ok(_) => {}
            Err(e) => return Err(format!("cannot read from {path:?}: {e}")),
        }
        zr.read_exact(&mut nb[1..]).map_err(|e| format!("cannot read from {path:?}: {e}"))?;
        let bucket_num = u64::from_le_bytes(nb);
        if bucket_num >= BUCKETS_COUNT as u64 {
            return Err(format!("unexpected bucketNum read from {path:?}: {bucket_num}; must be smaller than {BUCKETS_COUNT}"));
        }
        let b = Bucket::load(&mut zr, max_chunks).map_err(|e| format!("cannot load bucket[{bucket_num}] from {path:?}: {e}"))?;
        *slots[bucket_num as usize].lock().unwrap() = Some(b);
    }
}

fn remove_all(p: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(p) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(p),
        Ok(_) => std::fs::remove_file(p),
    }
}

/// `ioutil.TempDir(dir, "fastcache.tmp.")`.
fn tempdir_in(dir: &Path) -> std::io::Result<std::path::PathBuf> {
    let mut n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0)
        ^ (std::process::id() as u64) << 32;
    loop {
        let p = dir.join(format!("fastcache.tmp.{}", n % 1_000_000_000));
        match std::fs::create_dir(&p) {
            Ok(()) => return Ok(p),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n = n.wrapping_add(1),
            Err(e) => return Err(e),
        }
    }
}
