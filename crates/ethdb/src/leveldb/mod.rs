//! Port of `ethdb/leveldb`: the persistent key-value store.
//!
//! The Go implementation sits on goleveldb. This port uses the vendored Google LevelDB
//! 1.22 sources (see `build.rs`), whose file format goleveldb implements: a datadir
//! written by either side can be opened by the other (proven in `tests/`). Options follow
//! `leveldb.go` (`configureOptions`/`New`): bloom filter with 10 bits per key (under
//! goleveldb's filter name), snappy blocks, block cache = `cache/2` MiB, write buffer =
//! `cache/4` MiB, open-file cache = `handles`, seek compaction disabled, checksums verified
//! on read, minimum 16 MiB cache and 16 handles.
//!
//! Two deliberate patches to the vendored LevelDB keep a directory that Rust wrote readable by
//! goleveldb (the operator must be able to roll back to the Go binary): the bloom filter
//! policy name, and the sequence number recorded in the MANIFEST, which is the one persisted in
//! tables instead of the newest one handed out (goleveldb silently drops journal batches below
//! the MANIFEST sequence). On Linux the `LOCK` file is additionally `flock`ed like goleveldb does.

mod ffi;

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::{Arc, Mutex, RwLock};

use crate::batch::{Batch, Batcher};
use crate::database::{Closer, Compacter, KeyValueReader, KeyValueWriter, Stater};
use crate::error::{Error, Result};
use crate::iterator::{DbIterator, Iteratee};

const ERR_NOT_FOUND: &str = "leveldb: not found";
const ERR_CLOSED: &str = "leveldb: closed";
const ERR_READ_ONLY: &str = "leveldb: read-only mode";

/// Minimum amount of memory in megabytes to allocate to leveldb read and write caching,
/// split half and half (Go `minCache`).
pub const MIN_CACHE: usize = 16;
/// Minimum number of file handles to allocate to the open database files (Go `minHandles`).
pub const MIN_HANDLES: usize = 16;

const MIB: usize = 1024 * 1024;

/// The subset of goleveldb's `opt.Options` that `ethdb/leveldb` sets, with goleveldb's
/// defaults (8 MiB block cache, 4 MiB write buffer, 500 open files).
#[derive(Clone, Debug)]
pub struct Options {
    /// Bloom filter bits per key (`filter.NewBloomFilter(10)`).
    pub filter_bits_per_key: i32,
    /// `opt.Options.BlockCacheCapacity` in bytes.
    pub block_cache_capacity: usize,
    /// `opt.Options.WriteBuffer` in bytes (two of these are used internally).
    pub write_buffer: usize,
    /// `opt.Options.OpenFilesCacheCapacity`.
    pub open_files_cache_capacity: usize,
    /// `opt.Options.ReadOnly`: every mutation fails.
    ///
    /// Unlike goleveldb the underlying LevelDB still performs its usual open-time
    /// recovery housekeeping (new MANIFEST/log) on the directory.
    pub read_only: bool,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            filter_bits_per_key: 10,
            block_cache_capacity: 8 * MIB,
            write_buffer: 4 * MIB,
            open_files_cache_capacity: 500,
            read_only: false,
        }
    }
}

struct RawDb(*mut ffi::qldb, #[allow(dead_code)] Option<std::fs::File>);
// LevelDB's DB is thread-safe.
unsafe impl Send for RawDb {}
unsafe impl Sync for RawDb {}
impl Drop for RawDb {
    fn drop(&mut self) {
        unsafe { ffi::qldb_close(self.0) }
    }
}

mod meter;

struct Shared {
    slot: RwLock<Option<Arc<RawDb>>>,
    read_only: bool,
}

/// Go `leveldb.Database`. Cloning yields another handle to the same database.
#[derive(Clone)]
pub struct LevelDb {
    shared: Arc<Shared>,
    path: Arc<PathBuf>,
}

/// goleveldb locks `<dir>/LOCK` with `flock(2)` (`LOCK_EX`, `LOCK_SH` for read only databases),
/// LevelDB's own env with `fcntl(F_SETLK)`. On Linux the two do not exclude each other, so a
/// Go node and a Rust node could open the same chaindata concurrently; take the Go lock, and
/// only that one: the shim's `ExternalLockEnv` replaces LevelDB's fcntl lock, because on CIFS
/// without `nobrl` (Azure Files) an fcntl lock on a file this process holds flock on is refused
/// with EACCES and the database could not be opened. (On BSD/macOS both kinds of locks conflict,
/// so LevelDB's own lock already excludes goleveldb and taking `flock` in the same process would
/// collide with it.)
///
/// The lock is always exclusive, also for `read_only` opens, which goleveldb takes shared: this
/// LevelDB opens a database by recovering it (new log and MANIFEST, obsolete files removed), so a
/// "read only" open still writes the directory (writes through the handle are refused by
/// `check_writable`). Two of them at once, or one beside a goleveldb reader, would corrupt each
/// other; before the single lock LevelDB's exclusive fcntl lock kept that from happening.
/// Who holds the `LOCK` file when a non-blocking `flock` failed.
#[cfg(target_os = "linux")]
enum LockHolder {
    /// A just-forked child of this process that still holds an inherited copy of the LOCK
    /// descriptor and has not exec'd yet.
    UnexecedChild,
    /// Real contention: another handle of this process, or another process/node/database.
    Other,
    /// No descriptor to the file was visible (the holder may be exiting, or its /proc
    /// entries are not readable).
    NoneVisible,
}

/// Classify the holder of the lock on `lock_path`, ignoring the descriptor `own_fd` we just
/// opened for this attempt.
///
/// `fork(2)` copies the descriptor table and an `flock` lock belongs to the open file
/// description, so a child created by another thread while the database is open keeps the
/// lock after the parent closes the database, until the child calls `execve` (every
/// descriptor here is close-on-exec) or exits. A concurrent process spawn in another thread
/// would otherwise make the next open of a just-closed database fail with EWOULDBLOCK, so
/// that case is waited for; genuine contention is reported immediately.
#[cfg(target_os = "linux")]
fn holder_is_own_unexeced_child(me: u32, ppid: Option<u32>, exe: Option<&Path>, self_exe: Option<&Path>) -> bool {
    ppid == Some(me)
        && match exe {
            // `/proc/<pid>/exe` becomes unreadable as the child tears down its mm on the
            // way out, while its inherited descriptor is still open (exit_mm precedes
            // exit_files). Only a direct child of ours qualifies; genuine holders of
            // another ppid or another executable remain contention.
            None => true,
            Some(e) => self_exe == Some(e),
        }
}

#[cfg(target_os = "linux")]
fn lock_holder(lock_path: &Path, own_fd: c_int) -> LockHolder {
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::io::RawFd;

    let target = match std::fs::metadata(lock_path) {
        Ok(m) => (m.dev(), m.ino()),
        Err(_) => return LockHolder::NoneVisible,
    };
    let me = std::process::id();
    let self_exe = std::fs::read_link("/proc/self/exe").ok();
    let pids = match std::fs::read_dir("/proc") {
        Ok(rd) => rd,
        Err(_) => return LockHolder::NoneVisible,
    };
    let mut inherited = false;
    let mut visible = false;
    for e in pids.flatten() {
        let pid: u32 = match e.file_name().to_str().and_then(|s| s.parse().ok()) {
            Some(p) => p,
            None => continue,
        };
        let fds = match std::fs::read_dir(format!("/proc/{pid}/fd")) {
            Ok(rd) => rd,
            Err(_) => continue,
        };
        let mut holds = false;
        for f in fds.flatten() {
            if pid == me {
                let fd: Option<RawFd> = f.file_name().to_str().and_then(|s| s.parse().ok());
                if fd == Some(own_fd) {
                    continue;
                }
            }
            if let Ok(m) = std::fs::metadata(f.path()) {
                if (m.dev(), m.ino()) == target {
                    holds = true;
                    break;
                }
            }
        }
        if !holds {
            continue;
        }
        visible = true;
        if pid == me {
            // another open handle of this process holds the database
            return LockHolder::Other;
        }
        let ppid = std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|s| {
                let rest = s.rsplit_once(')')?.1.trim_start();
                rest.split_whitespace().nth(1)?.parse::<u32>().ok()
            });
        let exe = std::fs::read_link(format!("/proc/{pid}/exe")).ok();
        if !holder_is_own_unexeced_child(me, ppid, exe.as_deref(), self_exe.as_deref()) {
            return LockHolder::Other;
        }
        inherited = true;
    }
    if inherited {
        LockHolder::UnexecedChild
    } else if visible {
        LockHolder::Other
    } else {
        LockHolder::NoneVisible
    }
}

#[cfg(target_os = "linux")]
fn flock_dir(file: &std::fs::File, path: &Path) -> std::io::Result<()> {
    use std::os::unix::io::AsRawFd;
    let fd = file.as_raw_fd();
    let start = std::time::Instant::now();
    let child_deadline = start + std::time::Duration::from_secs(2);
    // The inherited copy may be in the middle of being closed (the child is exiting and its
    // /proc entry disappears), so give the kernel a moment from the first invisible scan
    // before treating an invisible holder as gone. Measuring from the first invisible scan
    // (not from the start of the open) keeps that grace even when the child exited only
    // after a long wait.
    let mut none_since: Option<std::time::Instant> = None;
    loop {
        if unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if err.kind() != std::io::ErrorKind::WouldBlock {
            return Err(err);
        }
        let now = std::time::Instant::now();
        match lock_holder(path, fd) {
            LockHolder::Other => return Err(err),
            LockHolder::UnexecedChild => {
                none_since = None;
                if now >= child_deadline {
                    return Err(err);
                }
            }
            LockHolder::NoneVisible => {
                let first = *none_since.get_or_insert(now);
                if now.duration_since(first) >= std::time::Duration::from_millis(100) {
                    return Err(err);
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

#[cfg(target_os = "linux")]
fn lock_dir(dir: &Path, read_only: bool) -> Result<Option<std::fs::File>> {
    let _ = read_only;
    let path = dir.join("LOCK");
    let file = match std::fs::OpenOptions::new().read(true).write(true).create(true).open(&path) {
        Ok(f) => f,
        // a read only file system: lock the existing file read only (flock needs no write access)
        Err(e) if read_only && e.kind() == std::io::ErrorKind::PermissionDenied => {
            std::fs::File::open(&path).map_err(|e| Error::other(format!("{e}")))?
        }
        Err(e) => return Err(Error::other(format!("{e}"))),
    };
    if let Err(e) = flock_dir(&file, &path) {
        return Err(Error::other(format!("{e}")));
    }
    Ok(Some(file))
}

#[cfg(not(target_os = "linux"))]
fn lock_dir(_dir: &Path, _read_only: bool) -> Result<Option<std::fs::File>> {
    Ok(None)
}

/// `strerror` text of an io error without Rust's " (os error N)" suffix (Go prints "no such file or directory").
fn os_error_text(e: &std::io::Error) -> String {
    let s = e.to_string();
    match s.find(" (os error") {
        Some(i) => s[..i].to_lowercase(),
        None => s.to_lowercase(),
    }
}

fn take_msg(msg: *mut c_char) -> String {
    if msg.is_null() {
        return String::new();
    }
    let s = unsafe { CStr::from_ptr(msg) }.to_string_lossy().into_owned();
    unsafe { ffi::qldb_free(msg as *mut _) };
    s
}

fn status(code: c_int, msg: *mut c_char) -> Result<()> {
    match code {
        0 => Ok(()),
        1 => {
            take_msg(msg);
            Err(Error::NotFound(ERR_NOT_FOUND))
        }
        _ => Err(Error::Other(take_msg(msg))),
    }
}

fn cpath(path: &Path) -> Result<CString> {
    use std::os::unix::ffi::OsStrExt;
    CString::new(path.as_os_str().as_bytes()).map_err(|_| Error::other("invalid database path"))
}

impl LevelDb {
    /// Go `leveldb.New(file, cache, handles, namespace, readonly)`. `cache` is in MiB.
    /// The `namespace` only names metrics in Go and is accepted for signature parity.
    pub fn new(
        file: impl AsRef<Path>,
        cache: usize,
        handles: usize,
        namespace: &str,
        readonly: bool,
    ) -> Result<LevelDb> {
        LevelDb::new_custom(file, namespace, |o| {
            // Ensure we have some minimal caching and file guarantees
            let cache = cache.max(MIN_CACHE);
            let handles = handles.max(MIN_HANDLES);
            o.open_files_cache_capacity = handles;
            o.block_cache_capacity = cache / 2 * MIB;
            o.write_buffer = cache / 4 * MIB; // Two of these are used internally
            if readonly {
                o.read_only = true;
            }
        })
    }

    /// Go `leveldb.NewCustom`: `customize` may modify the options.
    pub fn new_custom(
        file: impl AsRef<Path>,
        namespace: &str,
        customize: impl FnOnce(&mut Options),
    ) -> Result<LevelDb> {
        let mut options = Options::default();
        customize(&mut options);
        let db = LevelDb::open_with(file.as_ref(), &options)?;
        // Go registers the namespace's metrics and starts the `meter` goroutine for every database; here
        // only when metrics are enabled and the database is named (an unnamed one is not part of a node).
        if !namespace.is_empty() && quorum_metrics::enabled() {
            meter::start(&db, namespace);
        }
        Ok(db)
    }

    /// Opens (creating if needed) the database with explicit options, repairing it when it
    /// is reported corrupted (Go `leveldb.RecoverFile`).
    pub fn open_with(file: &Path, o: &Options) -> Result<LevelDb> {
        let path = cpath(file)?;
        if o.read_only {
            // goleveldb `OpenFile(path, readOnly)` does not create the directory: "stat <path>: ..."
            match std::fs::metadata(file) {
                Ok(m) if m.is_dir() => {}
                Ok(_) => return Err(Error::other(format!("leveldb/storage: open {}: not a directory", file.display()))),
                Err(e) => return Err(Error::other(format!("stat {}: {}", file.display(), os_error_text(&e)))),
            }
        } else {
            std::fs::create_dir_all(file).map_err(|e| Error::other(format!("{e}")))?;
        }
        let dir_lock = lock_dir(file, o.read_only)?;
        let try_open = || -> (c_int, *mut ffi::qldb, *mut c_char) {
            let mut db: *mut ffi::qldb = ptr::null_mut();
            let mut msg: *mut c_char = ptr::null_mut();
            let code = unsafe {
                ffi::qldb_open(
                    path.as_ptr(),
                    o.block_cache_capacity,
                    o.write_buffer,
                    o.open_files_cache_capacity as c_int,
                    o.filter_bits_per_key,
                    // the directory is already flocked: LevelDB must not lock it a second time
                    dir_lock.is_some() as c_int,
                    &mut db,
                    &mut msg,
                )
            };
            (code, db, msg)
        };
        let (mut code, mut db, mut msg) = try_open();
        if code == 2 {
            // corruption: rebuild the manifest from the tables and logs, then retry
            take_msg(msg);
            let mut rmsg: *mut c_char = ptr::null_mut();
            let rc = unsafe { ffi::qldb_repair(path.as_ptr(), &mut rmsg) };
            status(rc, rmsg)?;
            (code, db, msg) = try_open();
        }
        status(code, msg)?;
        Ok(LevelDb {
            shared: Arc::new(Shared {
                slot: RwLock::new(Some(Arc::new(RawDb(db, dir_lock)))),
                read_only: o.read_only,
            }),
            path: Arc::new(file.to_path_buf()),
        })
    }

    /// Go `Database.Path`: the path to the database directory.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn with_db<T>(&self, f: impl FnOnce(*mut ffi::qldb) -> T) -> Result<T> {
        let g = self.shared.slot.read().unwrap();
        match &*g {
            None => Err(Error::Closed(ERR_CLOSED)),
            Some(db) => Ok(f(db.0)),
        }
    }

    fn check_writable(&self) -> Result<()> {
        if self.shared.read_only {
            Err(Error::Other(ERR_READ_ONLY.into()))
        } else {
            Ok(())
        }
    }
}

impl KeyValueReader for LevelDb {
    fn has(&self, key: &[u8]) -> Result<bool> {
        let mut found: c_int = 0;
        let mut msg = ptr::null_mut();
        let code = self.with_db(|db| unsafe { ffi::qldb_has(db, key.as_ptr(), key.len(), &mut found, &mut msg) })?;
        status(code, msg)?;
        Ok(found != 0)
    }

    fn get(&self, key: &[u8]) -> Result<Vec<u8>> {
        let mut code: c_int = 0;
        let mut msg = ptr::null_mut();
        let h = self.with_db(|db| unsafe { ffi::qldb_get(db, key.as_ptr(), key.len(), &mut code, &mut msg) })?;
        status(code, msg)?;
        let out = unsafe { std::slice::from_raw_parts(ffi::qldb_str_data(h), ffi::qldb_str_len(h)) }.to_vec();
        unsafe { ffi::qldb_str_free(h) };
        Ok(out)
    }
}

impl KeyValueWriter for LevelDb {
    fn put(&self, key: &[u8], value: &[u8]) -> Result<()> {
        self.check_writable()?;
        let mut msg = ptr::null_mut();
        let code = self.with_db(|db| unsafe {
            ffi::qldb_put(db, key.as_ptr(), key.len(), value.as_ptr(), value.len(), &mut msg)
        })?;
        status(code, msg)
    }

    fn delete(&self, key: &[u8]) -> Result<()> {
        self.check_writable()?;
        let mut msg = ptr::null_mut();
        let code = self.with_db(|db| unsafe { ffi::qldb_delete(db, key.as_ptr(), key.len(), &mut msg) })?;
        status(code, msg)
    }
}

impl Closer for LevelDb {
    /// Flushes pending data and releases the database. The files are released once
    /// outstanding iterators are dropped as well.
    fn close(&self) -> Result<()> {
        let mut g = self.shared.slot.write().unwrap();
        match g.take() {
            Some(_) => Ok(()),
            None => Err(Error::Closed(ERR_CLOSED)),
        }
    }
}

impl Stater for LevelDb {
    /// Supported properties: `leveldb.num-files-at-level<N>`, `leveldb.stats`,
    /// `leveldb.compcount`, `leveldb.writedelay` and `leveldb.iostats` (goleveldb text layout). Other
    /// goleveldb properties are not available and report "leveldb: not found".
    fn stat(&self, property: &str) -> Result<String> {
        if property == "leveldb.iostats" {
            // goleveldb: "Read(MB):%.5f Write(MB):%.5f" of the bytes read from and written to the storage files
            let (mut r, mut w) = (0u64, 0u64);
            self.with_db(|db| unsafe { ffi::qldb_iostats(db, &mut r, &mut w) })?;
            return Ok(format!("Read(MB):{:.5} Write(MB):{:.5}", r as f64 / 1048576.0, w as f64 / 1048576.0));
        }
        let name = CString::new(property).map_err(|_| Error::NotFound(ERR_NOT_FOUND))?;
        let mut len = 0usize;
        let p = self.with_db(|db| unsafe { ffi::qldb_property(db, name.as_ptr(), &mut len) })?;
        if p.is_null() {
            return Err(Error::NotFound(ERR_NOT_FOUND));
        }
        let s = unsafe { std::slice::from_raw_parts(p as *const u8, len) };
        let out = String::from_utf8_lossy(s).into_owned();
        unsafe { ffi::qldb_free(p as *mut _) };
        Ok(out)
    }
}

impl Compacter for LevelDb {
    fn compact(&self, start: &[u8], limit: &[u8]) -> Result<()> {
        self.check_writable()?;
        self.with_db(|db| unsafe {
            let b = if start.is_empty() { ptr::null() } else { start.as_ptr() };
            let e = if limit.is_empty() { ptr::null() } else { limit.as_ptr() };
            ffi::qldb_compact_range(db, b, start.len(), e, limit.len())
        })
    }
}

impl Batcher for LevelDb {
    fn new_batch(&self) -> Box<dyn Batch> {
        Box::new(LdbBatch { db: self.clone(), inner: Mutex::new(BatchInner::new()) })
    }
}

/// Appends `v` as a LevelDB varint32.
fn put_varint(buf: &mut Vec<u8>, mut v: u32) {
    while v >= 0x80 {
        buf.push((v & 0x7f) as u8 | 0x80);
        v >>= 7;
    }
    buf.push(v as u8);
}

fn get_varint(buf: &[u8], pos: &mut usize) -> Option<usize> {
    let mut shift = 0;
    let mut v = 0usize;
    while *pos < buf.len() && shift <= 28 {
        let b = buf[*pos];
        *pos += 1;
        v |= ((b & 0x7f) as usize) << shift;
        if b & 0x80 == 0 {
            return Some(v);
        }
        shift += 7;
    }
    None
}

/// LevelDB `WriteBatch` serialization: 8 byte sequence, 4 byte count, then records
/// (`1 key value` for puts, `0 key` for deletes, lengths as varint32).
struct BatchInner {
    rep: Vec<u8>,
    count: u32,
    size: usize,
}

impl BatchInner {
    fn new() -> BatchInner {
        BatchInner { rep: vec![0; 12], count: 0, size: 0 }
    }
}

/// Batches with at least this many records are written in key order (see [`sorted_rep`]).
const SORT_MIN_RECORDS: u32 = 32;

/// Re-serialises a batch with its records stably sorted by key.
///
/// The records of one batch are applied atomically, so only the order of records with the same
/// key matters, and a stable sort keeps it. Inserting into the memtable in key order makes
/// every skip list search start from the path of the previous insert, which stays in cache;
/// batches of trie nodes are written in flush-list (random hash) order otherwise.
fn sorted_rep(rep: &[u8], count: u32) -> Option<Vec<u8>> {
    // (first 8 key bytes big endian, key start, key end, record start, record end): most
    // comparisons are decided by the prefix, without touching the batch memory
    let mut recs: Vec<(u64, usize, usize, usize, usize)> = Vec::with_capacity(count as usize);
    let mut pos = 12;
    while pos < rep.len() {
        let start = pos;
        let tag = rep[pos];
        pos += 1;
        let klen = get_varint(rep, &mut pos)?;
        let kstart = pos;
        pos = pos.checked_add(klen)?;
        if pos > rep.len() {
            return None;
        }
        if tag == 1 {
            let vlen = get_varint(rep, &mut pos)?;
            pos = pos.checked_add(vlen)?;
            if pos > rep.len() {
                return None;
            }
        } else if tag != 0 {
            return None;
        }
        let mut pre = [0u8; 8];
        let n = klen.min(8);
        pre[..n].copy_from_slice(&rep[kstart..kstart + n]);
        recs.push((u64::from_be_bytes(pre), kstart, kstart + klen, start, pos));
    }
    if recs.len() != count as usize {
        return None;
    }
    // the record offset is the final tie breaker, which makes the unstable sort stable
    recs.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| rep[a.1..a.2].cmp(&rep[b.1..b.2])).then_with(|| a.3.cmp(&b.3)));
    let mut out = Vec::with_capacity(rep.len());
    out.extend_from_slice(&rep[..12]);
    for r in recs {
        out.extend_from_slice(&rep[r.3..r.4]);
    }
    Some(out)
}

struct LdbBatch {
    db: LevelDb,
    inner: Mutex<BatchInner>,
}

impl KeyValueWriter for LdbBatch {
    fn put(&self, key: &[u8], value: &[u8]) -> Result<()> {
        let mut b = self.inner.lock().unwrap();
        b.rep.push(1);
        put_varint(&mut b.rep, key.len() as u32);
        b.rep.extend_from_slice(key);
        put_varint(&mut b.rep, value.len() as u32);
        b.rep.extend_from_slice(value);
        b.count += 1;
        b.size += value.len();
        Ok(())
    }

    fn delete(&self, key: &[u8]) -> Result<()> {
        let mut b = self.inner.lock().unwrap();
        b.rep.push(0);
        put_varint(&mut b.rep, key.len() as u32);
        b.rep.extend_from_slice(key);
        b.count += 1;
        b.size += key.len();
        Ok(())
    }
}

impl Batch for LdbBatch {
    fn value_size(&self) -> usize {
        self.inner.lock().unwrap().size
    }

    fn write(&self) -> Result<()> {
        self.db.check_writable()?;
        let mut b = self.inner.lock().unwrap();
        let count = b.count;
        b.rep[8..12].copy_from_slice(&count.to_le_bytes());
        let sorted = if count >= SORT_MIN_RECORDS { sorted_rep(&b.rep, count) } else { None };
        let rep: &[u8] = sorted.as_deref().unwrap_or(&b.rep);
        let mut msg = ptr::null_mut();
        let code = self.db.with_db(|db| unsafe { ffi::qldb_write(db, rep.as_ptr(), rep.len(), &mut msg) })?;
        status(code, msg)
    }

    fn reset(&self) {
        let mut b = self.inner.lock().unwrap();
        b.rep.truncate(12);
        b.rep[..12].fill(0);
        b.count = 0;
        b.size = 0;
    }

    fn replay(&self, w: &dyn KeyValueWriter) -> Result<()> {
        let b = self.inner.lock().unwrap();
        let rep = &b.rep;
        let mut pos = 12;
        while pos < rep.len() {
            let tag = rep[pos];
            pos += 1;
            let klen = get_varint(rep, &mut pos).ok_or_else(|| Error::other("leveldb: corrupted batch"))?;
            let key = &rep[pos..pos + klen];
            pos += klen;
            if tag == 1 {
                let vlen = get_varint(rep, &mut pos).ok_or_else(|| Error::other("leveldb: corrupted batch"))?;
                let value = &rep[pos..pos + vlen];
                pos += vlen;
                w.put(key, value)?;
            } else {
                w.delete(key)?;
            }
        }
        Ok(())
    }
}

impl Iteratee for LevelDb {
    fn new_iterator(&self, prefix: &[u8], start: &[u8]) -> Box<dyn DbIterator> {
        // Go bytesPrefixRange: util.BytesPrefix(prefix) with Start extended by `start`.
        let mut seek = prefix.to_vec();
        seek.extend_from_slice(start);
        let limit = bytes_prefix_limit(prefix);
        let g = self.shared.slot.read().unwrap();
        let (db, it) = match &*g {
            Some(db) => (Some(db.clone()), unsafe { ffi::qldb_iter_new(db.0) }),
            None => (None, ptr::null_mut()),
        };
        Box::new(LdbIterator { _db: db, it, seek, limit, inited: false, done: false })
    }
}

/// Exclusive upper bound of the keys that start with `prefix` (goleveldb
/// `util.BytesPrefix(prefix).Limit`); `None` when unbounded.
fn bytes_prefix_limit(prefix: &[u8]) -> Option<Vec<u8>> {
    let mut limit = prefix.to_vec();
    while let Some(&last) = limit.last() {
        if last < 0xff {
            *limit.last_mut().unwrap() += 1;
            return Some(limit);
        }
        limit.pop();
    }
    None
}

struct LdbIterator {
    _db: Option<Arc<RawDb>>,
    it: *mut ffi::qldb_iter,
    seek: Vec<u8>,
    limit: Option<Vec<u8>>,
    inited: bool,
    done: bool,
}
unsafe impl Send for LdbIterator {}

impl DbIterator for LdbIterator {
    fn next(&mut self) -> bool {
        if self.it.is_null() || self.done {
            return false;
        }
        unsafe {
            if !self.inited {
                self.inited = true;
                if self.seek.is_empty() {
                    ffi::qldb_iter_first(self.it);
                } else {
                    ffi::qldb_iter_seek(self.it, self.seek.as_ptr(), self.seek.len());
                }
            } else {
                ffi::qldb_iter_next(self.it);
            }
            if ffi::qldb_iter_valid(self.it) == 0 {
                self.done = true;
                return false;
            }
            if let Some(limit) = &self.limit {
                if self.key() >= &limit[..] {
                    self.done = true;
                    return false;
                }
            }
        }
        true
    }

    fn error(&self) -> Result<()> {
        if self.it.is_null() {
            return Err(Error::Closed(ERR_CLOSED));
        }
        let mut msg = ptr::null_mut();
        let code = unsafe { ffi::qldb_iter_status(self.it, &mut msg) };
        status(code, msg)
    }

    fn key(&self) -> &[u8] {
        if self.it.is_null() || self.done || !self.inited {
            return &[];
        }
        unsafe {
            let mut len = 0usize;
            let p = ffi::qldb_iter_key(self.it, &mut len);
            std::slice::from_raw_parts(p, len)
        }
    }

    fn value(&self) -> &[u8] {
        if self.it.is_null() || self.done || !self.inited {
            return &[];
        }
        unsafe {
            let mut len = 0usize;
            let p = ffi::qldb_iter_value(self.it, &mut len);
            std::slice::from_raw_parts(p, len)
        }
    }

    fn release(&mut self) {
        if !self.it.is_null() {
            unsafe { ffi::qldb_iter_free(self.it) };
            self.it = ptr::null_mut();
        }
        self.done = true;
        // the database may only be dropped after the C++ iterator is gone
        self._db = None;
    }
}

impl Drop for LdbIterator {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dbtest;

    /// A scratch directory removed when dropped, also when the test fails.
    struct TmpDir(PathBuf);
    impl std::ops::Deref for TmpDir {
        type Target = PathBuf;
        fn deref(&self) -> &PathBuf {
            &self.0
        }
    }
    impl AsRef<Path> for TmpDir {
        fn as_ref(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TmpDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn tempdir(name: &str) -> TmpDir {
        let d = std::env::temp_dir().join(format!("quorum-ethdb-{}-{}-{:?}", name, std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        TmpDir(d)
    }

    #[test]
    fn database_suite() {
        let base = tempdir("suite");
        let n = std::sync::atomic::AtomicUsize::new(0);
        dbtest::test_database_suite(|| {
            let i = n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::new(LevelDb::new(base.join(format!("db{i}")), 16, 16, "", false).unwrap())
        });
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Memtable insertion of one batch of random 32 byte keys, written as submitted and in key
    /// order (run with `--ignored --nocapture`).
    #[test]
    #[ignore]
    fn bench_sorted_batch_write() {
        let mut x = 0x2545f4914f6cdd1du64;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let n = 100_000;
        let mut rep = vec![0u8; 12];
        for _ in 0..n {
            let mut k = [0u8; 32];
            for c in k.chunks_mut(8) {
                c.copy_from_slice(&next().to_le_bytes());
            }
            rep.push(1);
            put_varint(&mut rep, 32);
            rep.extend_from_slice(&k);
            put_varint(&mut rep, 100);
            rep.extend_from_slice(&[7u8; 100]);
        }
        rep[8..12].copy_from_slice(&(n as u32).to_le_bytes());
        let t = std::time::Instant::now();
        let sorted = sorted_rep(&rep, n as u32).unwrap();
        let sort_time = t.elapsed();
        for round in 0..4 {
            for (name, r) in [("as submitted", &rep), ("sorted", &sorted)] {
                let d = tempdir(&format!("bench{round}{}", name.len()));
                let db = LevelDb::new(&d, 512, 16, "", false).unwrap();
                let t = std::time::Instant::now();
                let mut msg = ptr::null_mut();
                let code = db.with_db(|h| unsafe { ffi::qldb_write(h, r.as_ptr(), r.len(), &mut msg) }).unwrap();
                status(code, msg).unwrap();
                println!("round {round} {name}: {:?} (sorting itself {:?})", t.elapsed(), sort_time);
                drop(db);
                let _ = std::fs::remove_dir_all(&d);
            }
        }
    }

    #[test]
    fn prefix_limit() {
        assert_eq!(bytes_prefix_limit(b"ka"), Some(b"kb".to_vec()));
        assert_eq!(bytes_prefix_limit(&[1, 0xff, 0xff]), Some(vec![2]));
        assert_eq!(bytes_prefix_limit(&[0xff]), None);
        assert_eq!(bytes_prefix_limit(&[]), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn holder_classification_accepts_own_child_with_unreadable_exe() {
        let me = 4242;
        let self_exe = Path::new("/proc/4242/exe");
        let other_exe = Path::new("/usr/bin/other");
        // an own child whose /proc/<pid>/exe is unreadable while it exits (old code
        // classified this as contention and failed the open with EAGAIN)
        assert!(holder_is_own_unexeced_child(me, Some(me), None, Some(self_exe)));
        // an own unexeced child still has our executable
        assert!(holder_is_own_unexeced_child(me, Some(me), Some(self_exe), Some(self_exe)));
        // a child that exec'd another program is a real holder
        assert!(!holder_is_own_unexeced_child(me, Some(me), Some(other_exe), Some(self_exe)));
        // someone else's process is real contention, readable exe or not
        assert!(!holder_is_own_unexeced_child(me, Some(1), None, Some(self_exe)));
        assert!(!holder_is_own_unexeced_child(me, None, None, Some(self_exe)));
        // unreadable self exe: only a matching readable exe is provably ours (old policy)
        assert!(!holder_is_own_unexeced_child(me, Some(me), Some(self_exe), None));
    }

    #[test]
    fn errors_and_close() {
        let d = tempdir("err");
        let db = LevelDb::new(&d, 16, 16, "", false).unwrap();
        assert_eq!(db.get(b"x").unwrap_err().to_string(), "leveldb: not found");
        db.put(b"x", b"y").unwrap();
        db.close().unwrap();
        assert_eq!(db.get(b"x").unwrap_err().to_string(), "leveldb: closed");
        // the directory lock is released: reopen and read back
        let db = LevelDb::new(&d, 16, 16, "", false).unwrap();
        assert_eq!(db.get(b"x").unwrap(), b"y");
        let ro = {
            db.close().unwrap();
            LevelDb::new(&d, 16, 16, "", true).unwrap()
        };
        assert!(ro.put(b"a", b"b").is_err());
        assert_eq!(ro.get(b"x").unwrap(), b"y");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn stats_properties() {
        let d = tempdir("stat");
        let db = LevelDb::new(&d, 16, 16, "", false).unwrap();
        for i in 0..1000u32 {
            db.put(&i.to_be_bytes(), &[7u8; 100]).unwrap();
        }
        db.compact(&[], &[]).unwrap();
        let s = db.stat("leveldb.stats").unwrap();
        assert!(s.starts_with("Compactions\n Level |   Tables   |"), "{s}");
        assert!(s.contains(" Total | "));
        assert!(db.stat("leveldb.compcount").unwrap().starts_with("MemComp:"));
        assert!(db.stat("leveldb.writedelay").unwrap().starts_with("DelayN:"));
        assert!(db.stat("leveldb.num-files-at-level0").is_ok());
        assert!(db.stat("leveldb.nonsense").unwrap_err().is_not_found());
        let _ = std::fs::remove_dir_all(&d);
    }
}
