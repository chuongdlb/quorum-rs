//! Port of `core/rawdb/freezer_table.go`: a single chained data table of the freezer.
//!
//! On-disk layout (byte-compatible with Go): `<name>.cidx`/`<name>.ridx` is the index file
//! of 6 byte entries (`u16` big endian file number, `u32` big endian end offset), entry 0
//! carrying the tail file number and the number of items deleted from the tail;
//! `<name>.NNNN.cdat`/`.rdat` are the data files (snappy block format, unless the table is
//! uncompressed).

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use quorum_metrics::{new_registered_gauge, new_registered_meter, Gauge, Meter};

use crate::error::{Error, Result};

pub const ERR_CLOSED: &str = "closed";
pub const ERR_OUT_OF_BOUNDS: &str = "out of bounds";
pub const ERR_NOT_SUPPORTED: &str = "this operation is not supported";

/// Size of one index entry in bytes.
pub const INDEX_ENTRY_SIZE: u64 = 6;

/// Default maximum data file size: 2 * 1000 * 1000 * 1000 bytes.
pub const DEFAULT_MAX_FILE_SIZE: u32 = 2 * 1000 * 1000 * 1000;

/// Go `indexEntry`: the number of the file that the data resides in, as well as the
/// offset within the file to the end of the data. Serialised the file number is a `u16`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IndexEntry {
    pub filenum: u32,
    pub offset: u32,
}

impl IndexEntry {
    fn unmarshal(b: &[u8]) -> IndexEntry {
        IndexEntry {
            filenum: u16::from_be_bytes([b[0], b[1]]) as u32,
            offset: u32::from_be_bytes([b[2], b[3], b[4], b[5]]),
        }
    }

    fn marshal(&self) -> [u8; 6] {
        let mut b = [0u8; 6];
        b[..2].copy_from_slice(&(self.filenum as u16).to_be_bytes());
        b[2..].copy_from_slice(&self.offset.to_be_bytes());
        b
    }
}

/// Counters standing in for the Go read/write meters and size gauge shared by all tables
/// of a freezer.
#[derive(Default)]
pub struct FreezerMetrics {
    pub read: AtomicU64,
    pub write: AtomicU64,
    pub size: AtomicI64,
    /// The registered metrics `<namespace>ancient/read|write|size` (no-ops unless metrics are enabled).
    meters: Option<FreezerMeters>,
}

struct FreezerMeters {
    read: Arc<dyn Meter>,
    write: Arc<dyn Meter>,
    size: Arc<dyn Gauge>,
}

impl std::fmt::Debug for FreezerMetrics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FreezerMetrics").field("read", &self.read).field("write", &self.write).field("size", &self.size).finish()
    }
}

impl FreezerMetrics {
    /// The counters of a freezer of `namespace` (Go `NewFreezer`: `<namespace>ancient/read`, `ancient/write` meters
    /// and the `ancient/size` gauge, shared by all tables).
    pub fn registered(namespace: &str) -> FreezerMetrics {
        FreezerMetrics {
            meters: Some(FreezerMeters {
                read: new_registered_meter(&format!("{namespace}ancient/read"), None),
                write: new_registered_meter(&format!("{namespace}ancient/write"), None),
                size: new_registered_gauge(&format!("{namespace}ancient/size"), None),
            }),
            ..Default::default()
        }
    }

    fn mark_read(&self, n: u64) {
        self.read.fetch_add(n, Ordering::Relaxed);
        if let Some(m) = &self.meters {
            m.read.mark(n as i64);
        }
    }

    fn mark_write(&self, n: u64) {
        self.write.fetch_add(n, Ordering::Relaxed);
        if let Some(m) = &self.meters {
            m.write.mark(n as i64);
        }
    }

    fn size_inc(&self, n: i64) {
        self.size.fetch_add(n, Ordering::Relaxed);
        if let Some(m) = &self.meters {
            m.size.inc(n);
        }
    }

    fn size_dec(&self, n: i64) {
        self.size.fetch_sub(n, Ordering::Relaxed);
        if let Some(m) = &self.meters {
            m.size.dec(n);
        }
    }
}

#[derive(Clone, Copy)]
enum Opener {
    Append,
    ReadOnly,
    Truncated,
}

fn open_file(path: &Path, how: Opener) -> std::io::Result<File> {
    match how {
        Opener::Append => {
            // Opened without O_APPEND because it has differing behaviour during truncate
            // on different OSes; seek to the end for appending.
            let mut f = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
            f.seek(SeekFrom::End(0))?;
            Ok(f)
        }
        Opener::ReadOnly => OpenOptions::new().read(true).open(path),
        Opener::Truncated => OpenOptions::new().read(true).write(true).create(true).truncate(true).open(path),
    }
}

/// Resizes a freezer file and seeks to the end.
fn truncate_file(f: &mut File, size: i64) -> Result<()> {
    if size < 0 {
        return Err(Error::Io(std::io::Error::from_raw_os_error(libc::EINVAL)));
    }
    f.set_len(size as u64)?;
    f.seek(SeekFrom::End(0))?;
    Ok(())
}

/// Go `ReadAt` semantics: error when fewer than `buf.len()` bytes are available.
fn read_at_full(f: &File, buf: &mut [u8], off: u64) -> Result<()> {
    let mut done = 0;
    while done < buf.len() {
        let n = f.read_at(&mut buf[done..], off + done as u64)?;
        if n == 0 {
            return Err(Error::Static("EOF"));
        }
        done += n;
    }
    Ok(())
}

struct State {
    index: Option<File>,
    files: HashMap<u32, File>,
    head_present: bool,
    head_id: u32,
    tail_id: u32,
    /// Number of discarded items (deleted from the tail).
    item_offset: u32,
    /// Number of bytes written to the head file.
    head_bytes: u32,
}

/// Go `freezerTable`.
pub struct FreezerTable {
    /// Number of items stored in the table (including items removed from the tail).
    items: AtomicU64,
    no_compression: bool,
    max_file_size: u32,
    name: String,
    path: PathBuf,
    metrics: Arc<FreezerMetrics>,
    state: RwLock<State>,
}

impl FreezerTable {
    /// Go `NewFreezerTable`: opens the given path as a freezer table.
    pub fn new(path: impl AsRef<Path>, name: &str, disable_snappy: bool) -> Result<FreezerTable> {
        FreezerTable::new_table(path.as_ref(), name, Arc::new(FreezerMetrics::default()), disable_snappy)
    }

    /// Go `newTable`: opens a freezer table with default settings, 2G files.
    pub fn new_table(
        path: &Path,
        name: &str,
        metrics: Arc<FreezerMetrics>,
        disable_snappy: bool,
    ) -> Result<FreezerTable> {
        FreezerTable::new_custom(path, name, metrics, DEFAULT_MAX_FILE_SIZE, disable_snappy)
    }

    /// Go `newCustomTable`: opens a freezer table, creating the data and index files if
    /// they are non existent. Both files are truncated to the shortest common length to
    /// ensure they don't go out of sync.
    pub fn new_custom(
        path: &Path,
        name: &str,
        metrics: Arc<FreezerMetrics>,
        max_filesize: u32,
        no_compression: bool,
    ) -> Result<FreezerTable> {
        std::fs::create_dir_all(path)?;
        let idx_name = if no_compression { format!("{name}.ridx") } else { format!("{name}.cidx") };
        let offsets = open_file(&path.join(idx_name), Opener::Append)?;
        let table = FreezerTable {
            items: AtomicU64::new(0),
            no_compression,
            max_file_size: max_filesize,
            name: name.to_string(),
            path: path.to_path_buf(),
            metrics,
            state: RwLock::new(State {
                index: Some(offsets),
                files: HashMap::new(),
                head_present: false,
                head_id: 0,
                tail_id: 0,
                item_offset: 0,
                head_bytes: 0,
            }),
        };
        // repair any past inconsistency
        let size = {
            let mut st = table.state.write().unwrap();
            let r = table.repair(&mut st).and_then(|_| table.size_nolock(&st));
            match r {
                Ok(size) => size,
                Err(e) => {
                    table.close_state(&mut st);
                    return Err(e);
                }
            }
        };
        table.metrics.size_inc(size as i64);
        Ok(table)
    }

    /// The number of items stored in the table (including items removed from the tail).
    pub fn items(&self) -> u64 {
        self.items.load(Ordering::SeqCst)
    }

    /// Number of bytes written to the head data file.
    pub fn head_bytes(&self) -> u32 {
        self.state.read().unwrap().head_bytes
    }

    fn data_path(&self, num: u32) -> PathBuf {
        let ext = if self.no_compression { "rdat" } else { "cdat" };
        self.path.join(format!("{}.{:04}.{}", self.name, num, ext))
    }

    /// Opens (and caches) data file `num`. The caller holds the write lock.
    fn open_data_file<'a>(&self, st: &'a mut State, num: u32, how: Opener) -> Result<&'a mut File> {
        if !st.files.contains_key(&num) {
            let f = open_file(&self.data_path(num), how)?;
            st.files.insert(num, f);
        }
        Ok(st.files.get_mut(&num).unwrap())
    }

    /// Closes a file and removes it from the open file cache.
    fn release_file(st: &mut State, num: u32) {
        st.files.remove(&num);
    }

    /// Closes all open files with a higher number, and optionally also deletes the files.
    fn release_files_after(&self, st: &mut State, num: u32, remove: bool) {
        let doomed: Vec<u32> = st.files.keys().copied().filter(|n| *n > num).collect();
        for n in doomed {
            st.files.remove(&n);
            if remove {
                let _ = std::fs::remove_file(self.data_path(n));
            }
        }
    }

    /// Cross checks the head and the index file and truncates them to be in sync with
    /// each other after a potential crash / data loss.
    fn repair(&self, st: &mut State) -> Result<()> {
        let mut buffer = [0u8; INDEX_ENTRY_SIZE as usize];
        let index_size = |st: &State| -> Result<u64> { Ok(st.index.as_ref().unwrap().metadata()?.len()) };

        // If we've just created the files, initialize the index with the 0 indexEntry
        let size = index_size(st)?;
        if size == 0 {
            st.index.as_mut().unwrap().write_all(&buffer)?;
        }
        // Ensure the index is a multiple of indexEntrySize bytes
        let overflow = size % INDEX_ENTRY_SIZE;
        if overflow != 0 {
            let _ = truncate_file(st.index.as_mut().unwrap(), (size - overflow) as i64);
        }
        // Retrieve the file sizes and prepare for truncation
        let mut offsets_size = index_size(st)? as i64;

        // Read index zero, determine what file is the earliest and what item offset to use.
        // Like Go's ReadAt, a failed read leaves the buffer untouched.
        let _ = read_at_full(st.index.as_ref().unwrap(), &mut buffer, 0);
        let first_index = IndexEntry::unmarshal(&buffer);
        st.tail_id = first_index.filenum;
        st.item_offset = first_index.offset;

        let read_index = |st: &State, buf: &mut [u8; 6], off: i64| {
            if off >= 0 {
                let _ = read_at_full(st.index.as_ref().unwrap(), buf, off as u64);
            }
        };
        read_index(st, &mut buffer, offsets_size - INDEX_ENTRY_SIZE as i64);
        let mut last_index = IndexEntry::unmarshal(&buffer);
        self.open_data_file(st, last_index.filenum, Opener::Append)?;
        st.head_present = true;
        let mut content_size = st.files[&last_index.filenum].metadata()?.len() as i64;

        // Keep truncating both files until they come in sync
        let mut content_exp = last_index.offset as i64;
        while content_exp != content_size {
            // Truncate the head file to the last offset pointer
            if content_exp < content_size {
                truncate_file(st.files.get_mut(&last_index.filenum).unwrap(), content_exp)?;
                content_size = content_exp;
            }
            // Truncate the index to point within the head file
            if content_exp > content_size {
                truncate_file(st.index.as_mut().unwrap(), offsets_size - INDEX_ENTRY_SIZE as i64)?;
                offsets_size -= INDEX_ENTRY_SIZE as i64;
                read_index(st, &mut buffer, offsets_size - INDEX_ENTRY_SIZE as i64);
                let new_last_index = IndexEntry::unmarshal(&buffer);
                // We might have slipped back into an earlier head-file here
                if new_last_index.filenum != last_index.filenum {
                    // Release earlier opened file
                    FreezerTable::release_file(st, last_index.filenum);
                    self.open_data_file(st, new_last_index.filenum, Opener::Append)?;
                    content_size = st.files[&new_last_index.filenum].metadata()?.len() as i64;
                }
                last_index = new_last_index;
                content_exp = last_index.offset as i64;
            }
        }
        // Ensure all reparation changes have been written to disk
        st.index.as_ref().unwrap().sync_all()?;
        st.files[&last_index.filenum].sync_all()?;

        // Update the item and byte counters and return
        // (the last indexEntry points to the end of the data file)
        self.items.store(
            st.item_offset as u64 + (offsets_size as u64 / INDEX_ENTRY_SIZE - 1),
            Ordering::SeqCst,
        );
        st.head_bytes = content_size as u32;
        st.head_id = last_index.filenum;

        // Close opened files and preopen all files
        self.preopen(st)
    }

    /// Opens all files that the freezer will need, so that retrieval never has to take a
    /// write lock.
    fn preopen(&self, st: &mut State) -> Result<()> {
        // The repair might have already opened (some) files
        self.release_files_after(st, 0, false);
        // Open all except head in RDONLY
        for i in st.tail_id..st.head_id {
            self.open_data_file(st, i, Opener::ReadOnly)?;
        }
        // Open head in read/write
        let head_id = st.head_id;
        self.open_data_file(st, head_id, Opener::Append)?;
        st.head_present = true;
        Ok(())
    }

    /// Discards any recent data above the provided threshold number.
    pub fn truncate(&self, items: u64) -> Result<()> {
        let mut st = self.state.write().unwrap();
        // If our item count is correct, don't do anything
        let existing = self.items.load(Ordering::SeqCst);
        if existing <= items {
            return Ok(());
        }
        // We need to truncate, save the old size for metrics tracking
        let old_size = self.size_nolock(&st)?;
        // Something's out of sync, truncate the table's offset index
        truncate_file(st.index.as_mut().ok_or(Error::Static(ERR_CLOSED))?, ((items + 1) * INDEX_ENTRY_SIZE) as i64)?;
        // Calculate the new expected size of the data file and truncate it
        let mut buffer = [0u8; 6];
        read_at_full(st.index.as_ref().unwrap(), &mut buffer, items * INDEX_ENTRY_SIZE)?;
        let expected = IndexEntry::unmarshal(&buffer);

        // We might need to truncate back to older files
        if expected.filenum != st.head_id {
            // If already open for reading, force-reopen for writing
            FreezerTable::release_file(&mut st, expected.filenum);
            self.open_data_file(&mut st, expected.filenum, Opener::Append)?;
            // Release any files _after the current head -- both the previous head and any
            // files which may have been opened for reading
            self.release_files_after(&mut st, expected.filenum, true);
            // Set back the historic head
            st.head_id = expected.filenum;
        }
        let head_id = st.head_id;
        truncate_file(st.files.get_mut(&head_id).unwrap(), expected.offset as i64)?;
        // All data files truncated, set internal counters and return
        self.items.store(items, Ordering::SeqCst);
        st.head_bytes = expected.offset;

        // Retrieve the new size and update the total size counter
        let new_size = self.size_nolock(&st)?;
        self.metrics.size_dec(old_size as i64 - new_size as i64);
        Ok(())
    }

    fn close_state(&self, st: &mut State) {
        st.index = None;
        st.files.clear();
        st.head_present = false;
    }

    /// Closes all opened files.
    pub fn close(&self) -> Result<()> {
        let mut st = self.state.write().unwrap();
        self.close_state(&mut st);
        Ok(())
    }

    /// Injects a binary blob at the end of the freezer table. The item number is a
    /// precautionary parameter to ensure data correctness, but the table will reject
    /// already existing data.
    ///
    /// Note, this method will *not* flush any data to disk so be sure to explicitly
    /// fsync before irreversibly deleting data from the database.
    pub fn append(&self, item: u64, blob: &[u8]) -> Result<()> {
        // Encode the blob before the lock portion
        let encoded;
        let blob = if self.no_compression {
            blob
        } else {
            encoded = snap::raw::Encoder::new().compress_vec(blob).map_err(|e| Error::other(e.to_string()))?;
            &encoded[..]
        };
        let mut st = self.state.write().unwrap();
        // Ensure the table is still accessible
        if st.index.is_none() || !st.head_present {
            return Err(Error::Static(ERR_CLOSED));
        }
        // Ensure only the next item can be written, nothing else
        let items = self.items.load(Ordering::SeqCst);
        if items != item {
            return Err(Error::Other(format!("appending unexpected item: want {items}, have {item}")));
        }
        let b_len = blob.len() as u32;
        let (sum, overflow) = st.head_bytes.overflowing_add(b_len);
        if overflow || sum > self.max_file_size {
            // Writing would overflow, so we need to open a new data file. We open the next
            // file in truncated mode -- if this file already exists, we start over on it.
            let next_id = st.head_id + 1;
            self.open_data_file(&mut st, next_id, Opener::Truncated)?;
            // Close old file, and reopen in RDONLY mode
            let old = st.head_id;
            FreezerTable::release_file(&mut st, old);
            let _ = self.open_data_file(&mut st, old, Opener::ReadOnly);
            // Swap out the current head
            st.head_bytes = 0;
            st.head_id = next_id;
        }
        let head_id = st.head_id;
        (&*st.files.get(&head_id).unwrap()).write_all(blob)?;
        st.head_bytes = st.head_bytes.wrapping_add(b_len);
        let idx = IndexEntry { filenum: st.head_id, offset: st.head_bytes };
        // Write indexEntry
        st.index.as_mut().unwrap().write_all(&idx.marshal())?;

        self.metrics.mark_write(b_len as u64 + INDEX_ENTRY_SIZE);
        self.metrics.size_inc(b_len as i64 + INDEX_ENTRY_SIZE as i64);
        self.items.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    /// Returns the indexes for the item: start, end, file number.
    fn get_bounds(&self, st: &State, item: u64) -> Result<(u32, u32, u32)> {
        let index = st.index.as_ref().unwrap();
        let mut buffer = [0u8; 6];
        // Read second index
        read_at_full(index, &mut buffer, (item + 1) * INDEX_ENTRY_SIZE)?;
        let end_idx = IndexEntry::unmarshal(&buffer);
        // Read first index (unless it's the very first item)
        if item == 0 {
            // Special case if we're reading the first item in the freezer. We assume that
            // the first item always starts from zero (deletion is only supported by
            // files). The first item's metadata carries the 'global' offset.
            return Ok((0, end_idx.offset, end_idx.filenum));
        }
        read_at_full(index, &mut buffer, item * INDEX_ENTRY_SIZE)?;
        let start_idx = IndexEntry::unmarshal(&buffer);
        if start_idx.filenum != end_idx.filenum {
            // If a piece of data 'crosses' a data-file, it's actually in one piece on the
            // second data-file: use a zero start.
            return Ok((0, end_idx.offset, end_idx.filenum));
        }
        Ok((start_idx.offset, end_idx.offset, end_idx.filenum))
    }

    /// Looks up the data offset of an item with the given number and retrieves the raw
    /// binary blob from the data file (decoded when the table is compressed).
    pub fn retrieve(&self, item: u64) -> Result<Vec<u8>> {
        let blob = self.retrieve_raw(item)?;
        if self.no_compression {
            return Ok(blob);
        }
        snap::raw::Decoder::new().decompress_vec(&blob).map_err(|_| Error::Static("snappy: corrupt input"))
    }

    /// Like [`retrieve`](Self::retrieve) but does not decode compressed data.
    pub fn retrieve_raw(&self, item: u64) -> Result<Vec<u8>> {
        let st = self.state.read().unwrap();
        // Ensure the table and the item is accessible
        if st.index.is_none() || !st.head_present {
            return Err(Error::Static(ERR_CLOSED));
        }
        if self.items.load(Ordering::SeqCst) <= item {
            return Err(Error::Static(ERR_OUT_OF_BOUNDS));
        }
        // Ensure the item was not deleted from the tail either
        if st.item_offset as u64 > item {
            return Err(Error::Static(ERR_OUT_OF_BOUNDS));
        }
        let (start, end, filenum) = self.get_bounds(&st, item - st.item_offset as u64)?;
        let data_file = st.files.get(&filenum).ok_or_else(|| Error::Other(format!("missing data file {filenum}")))?;
        // Retrieve the data itself
        let len = end.checked_sub(start).ok_or_else(|| Error::other("invalid index entry: end before start"))?;
        let mut blob = vec![0u8; len as usize];
        read_at_full(data_file, &mut blob, start as u64)?;
        self.metrics.mark_read(blob.len() as u64 + 2 * INDEX_ENTRY_SIZE);
        Ok(blob)
    }

    /// Whether the specified item number exists in the freezer table.
    pub fn has(&self, number: u64) -> bool {
        self.items.load(Ordering::SeqCst) > number
    }

    /// The total data size in the freezer table.
    pub fn size(&self) -> Result<u64> {
        let st = self.state.read().unwrap();
        self.size_nolock(&st)
    }

    fn size_nolock(&self, st: &State) -> Result<u64> {
        let index = st.index.as_ref().ok_or(Error::Static(ERR_CLOSED))?;
        let stat_size = index.metadata()?.len();
        Ok(self.max_file_size as u64 * (st.head_id.wrapping_sub(st.tail_id)) as u64
            + st.head_bytes as u64
            + stat_size)
    }

    /// Pushes any pending data from memory out to disk. This is an expensive operation,
    /// so use it with care.
    pub fn sync(&self) -> Result<()> {
        let st = self.state.read().unwrap();
        let index = st.index.as_ref().ok_or(Error::Static(ERR_CLOSED))?;
        index.sync_all()?;
        match st.files.get(&st.head_id) {
            Some(head) if st.head_present => Ok(head.sync_all()?),
            _ => Err(Error::Static(ERR_CLOSED)),
        }
    }

    /// Go `DumpIndex`: a debug print utility, can also be used to analyse a live table.
    pub fn dump_index(&self, start: i64, stop: i64) {
        let st = self.state.read().unwrap();
        let Some(index) = st.index.as_ref() else { return };
        println!("| number | fileno | offset |");
        println!("|--------|--------|--------|");
        let mut i = start as u64;
        loop {
            let mut buf = [0u8; 6];
            if read_at_full(index, &mut buf, i * INDEX_ENTRY_SIZE).is_err() {
                break;
            }
            let e = IndexEntry::unmarshal(&buf);
            println!("|  {:03}   |  {:03}   |  {:03}   | ", i, e.filenum, e.offset);
            if stop > 0 && i as i64 >= stop {
                break;
            }
            i += 1;
        }
        println!("|--------------------------|");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// A scratch directory removed when the test succeeds (kept when it panics, for inspection).
    struct TmpDir(PathBuf);

    impl std::ops::Deref for TmpDir {
        type Target = PathBuf;
        fn deref(&self) -> &PathBuf {
            &self.0
        }
    }

    impl Drop for TmpDir {
        fn drop(&mut self) {
            if !std::thread::panicking() {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    fn tmp() -> TmpDir {
        static N: AtomicUsize = AtomicUsize::new(0);
        let d = std::env::temp_dir().join(format!(
            "quorum-freezer-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&d).unwrap();
        TmpDir(d)
    }

    fn metrics() -> Arc<FreezerMetrics> {
        Arc::new(FreezerMetrics::default())
    }

    fn open(dir: &Path, name: &str, max: u32, no_compression: bool) -> FreezerTable {
        FreezerTable::new_custom(dir, name, metrics(), max, no_compression).unwrap()
    }

    /// Gets a chunk of data, filled with `b`.
    fn get_chunk(size: usize, b: u8) -> Vec<u8> {
        vec![b; size]
    }

    fn assert_file_size(f: &Path, size: u64) {
        assert_eq!(std::fs::metadata(f).unwrap().len(), size, "{f:?}");
    }

    fn truncate_to(f: &Path, size: u64) {
        let file = OpenOptions::new().write(true).open(f).unwrap();
        file.set_len(size).unwrap();
    }

    /// TestFreezerBasics
    #[test]
    fn freezer_basics() {
        let dir = tmp();
        let f = open(&dir, "unittest", 50, true);
        // Write 15 bytes 255 times, results in 85 files
        for x in 0..255u64 {
            f.append(x, &get_chunk(15, x as u8)).unwrap();
        }
        for y in 0..255u64 {
            assert_eq!(f.retrieve(y).unwrap(), get_chunk(15, y as u8), "test {y}");
        }
        // Check that we cannot read too far
        assert!(f.retrieve(255).unwrap_err().is_static(ERR_OUT_OF_BOUNDS));
    }

    /// TestFreezerBasicsClosing: closes and reopens the freezer between every operation.
    #[test]
    fn freezer_basics_closing() {
        let dir = tmp();
        let mut f = open(&dir, "basics-close", 50, true);
        for x in 0..255u64 {
            f.append(x, &get_chunk(15, x as u8)).unwrap();
            f.close().unwrap();
            f = open(&dir, "basics-close", 50, true);
        }
        for y in 0..255u64 {
            assert_eq!(f.retrieve(y).unwrap(), get_chunk(15, y as u8), "test {y}");
            f.close().unwrap();
            f = open(&dir, "basics-close", 50, true);
        }
    }

    /// TestFreezerRepairDanglingHead: recover if index entries are removed.
    #[test]
    fn freezer_repair_dangling_head() {
        let dir = tmp();
        {
            let f = open(&dir, "dangling_headtest", 50, true);
            for x in 0..255u64 {
                f.append(x, &get_chunk(15, x as u8)).unwrap();
            }
            f.retrieve(0xfe).unwrap();
            f.close().unwrap();
        }
        let idx = dir.join("dangling_headtest.ridx");
        let size = std::fs::metadata(&idx).unwrap().len();
        truncate_to(&idx, size - 4); // Remove 4 bytes
        let f = open(&dir, "dangling_headtest", 50, true);
        assert!(f.retrieve(0xff).is_err(), "Expected error for missing index entry");
        f.retrieve(0xfd).unwrap();
    }

    /// TestFreezerRepairDanglingHeadLarge: very many index entries removed.
    #[test]
    fn freezer_repair_dangling_head_large() {
        let dir = tmp();
        {
            let f = open(&dir, "dangling_headtest", 50, true);
            for x in 0..0xffu64 {
                f.append(x, &get_chunk(15, x as u8)).unwrap();
            }
            f.retrieve(f.items() - 1).unwrap();
            f.close().unwrap();
        }
        // Remove everything but the first item, and leave data unaligned:
        // 0-indexEntry, 1-indexEntry, corrupt-indexEntry
        truncate_to(&dir.join("dangling_headtest.ridx"), INDEX_ENTRY_SIZE + INDEX_ENTRY_SIZE + INDEX_ENTRY_SIZE / 2);
        {
            let f = open(&dir, "dangling_headtest", 50, true);
            f.retrieve(0).unwrap();
            assert!(f.retrieve(1).is_err(), "Expected error for missing index entry");
            // We should now be able to store items again, from item = 1
            for x in 1..0xffu64 {
                f.append(x, &get_chunk(15, !(x as u8))).unwrap();
            }
            f.close().unwrap();
        }
        // And if we open it, we should now be able to read all of them (new values)
        let f = open(&dir, "dangling_headtest", 50, true);
        for y in 1..255u64 {
            assert_eq!(f.retrieve(y).unwrap(), get_chunk(15, !(y as u8)), "test {y}");
        }
    }

    /// TestSnappyDetection: we fail to open a snappy database and vice versa.
    #[test]
    fn snappy_detection() {
        let dir = tmp();
        {
            let f = open(&dir, "snappytest", 50, true);
            for x in 0..0xffu64 {
                f.append(x, &get_chunk(15, x as u8)).unwrap();
            }
            f.close().unwrap();
        }
        // Open without snappy
        {
            let f = open(&dir, "snappytest", 50, false);
            assert!(f.retrieve(0).is_err(), "expected empty table");
        }
        // Open with snappy
        let f = open(&dir, "snappytest", 50, true);
        f.retrieve(0xfe).unwrap();
    }

    /// TestFreezerRepairDanglingIndex: the index has more entries than there is data.
    #[test]
    fn freezer_repair_dangling_index() {
        let dir = tmp();
        {
            let f = open(&dir, "dangling_indextest", 50, true);
            // Write 15 bytes 9 times : 150 bytes
            for x in 0..9u64 {
                f.append(x, &get_chunk(15, x as u8)).unwrap();
            }
            f.retrieve(f.items() - 1).unwrap();
            f.close().unwrap();
            // File sizes should be 45, 45, 45 : items[3, 3, 3)
        }
        let file_to_crop = dir.join("dangling_indextest.0002.rdat");
        assert_file_size(&file_to_crop, 45);
        truncate_to(&file_to_crop, 20); // 45, 45, 20
        // It should restore the file(s) to 45, 45, 15 with 3+3+1 items
        let f = open(&dir, "dangling_indextest", 50, true);
        assert_eq!(f.items(), 7);
        assert_file_size(&file_to_crop, 15);
    }

    #[test]
    fn freezer_truncate() {
        let dir = tmp();
        {
            let f = open(&dir, "truncation", 50, true);
            for x in 0..30u64 {
                f.append(x, &get_chunk(15, x as u8)).unwrap();
            }
            f.retrieve(f.items() - 1).unwrap();
            f.close().unwrap();
        }
        let f = open(&dir, "truncation", 50, true);
        f.truncate(10).unwrap(); // 150 bytes
        assert_eq!(f.items(), 10);
        // 45, 45, 45, 15 -- bytes should be 15
        assert_eq!(f.head_bytes(), 15);
    }

    /// TestFreezerRepairFirstFile: a head file with the very first item only half-written.
    #[test]
    fn freezer_repair_first_file() {
        let dir = tmp();
        {
            let f = open(&dir, "truncationfirst", 50, true);
            // Write 80 bytes, splitting out into two files
            f.append(0, &get_chunk(40, 0xFF)).unwrap();
            f.append(1, &get_chunk(40, 0xEE)).unwrap();
            f.retrieve(f.items() - 1).unwrap();
            f.close().unwrap();
        }
        // Truncate the file in half
        let file_to_crop = dir.join("truncationfirst.0001.rdat");
        assert_file_size(&file_to_crop, 40);
        truncate_to(&file_to_crop, 20);
        {
            let f = open(&dir, "truncationfirst", 50, true);
            assert_eq!(f.items(), 1);
            // Write 40 bytes
            f.append(1, &get_chunk(40, 0xDD)).unwrap();
            f.close().unwrap();
            // Should have been truncated down to zero and then 40 written
            assert_file_size(&file_to_crop, 40);
        }
    }

    /// TestFreezerReadAndTruncate: read so files are open readonly, truncate so those files
    /// are removed, and check that the table can be written again.
    #[test]
    fn freezer_read_and_truncate() {
        let dir = tmp();
        {
            let f = open(&dir, "read_truncate", 50, true);
            for x in 0..30u64 {
                f.append(x, &get_chunk(15, x as u8)).unwrap();
            }
            f.retrieve(f.items() - 1).unwrap();
            f.close().unwrap();
        }
        let f = open(&dir, "read_truncate", 50, true);
        assert_eq!(f.items(), 30);
        for y in 0..30u64 {
            let _ = f.retrieve(y);
        }
        // Now, truncate back to zero
        f.truncate(0).unwrap();
        // Write the data again
        for x in 0..30u64 {
            f.append(x, &get_chunk(15, !(x as u8))).unwrap();
        }
        f.close().unwrap();
    }

    #[test]
    fn offset() {
        let dir = tmp();
        let name = "offset";
        {
            let f = open(&dir, name, 40, true);
            // Write 6 x 20 bytes, splitting out into three files
            f.append(0, &get_chunk(20, 0xFF)).unwrap();
            f.append(1, &get_chunk(20, 0xEE)).unwrap();
            f.append(2, &get_chunk(20, 0xdd)).unwrap();
            f.append(3, &get_chunk(20, 0xcc)).unwrap();
            f.append(4, &get_chunk(20, 0xbb)).unwrap();
            f.append(5, &get_chunk(20, 0xaa)).unwrap();
            f.dump_index(0, 100);
            f.close().unwrap();
        }
        // Now crop it.
        {
            // delete files 0 and 1
            for i in 0..2 {
                std::fs::remove_file(dir.join(format!("{name}.{i:04}.rdat"))).unwrap();
            }
            // Read the index file
            let p = dir.join(format!("{name}.ridx"));
            let index_file = OpenOptions::new().read(true).write(true).open(&p).unwrap();
            let mut index_buf = vec![0u8; 7 * INDEX_ENTRY_SIZE as usize];
            read_at_full(&index_file, &mut index_buf, 0).unwrap();
            // Update the index file, so that we store [ file = 2, offset = 4 ] at index zero
            let zero_index = IndexEntry { filenum: 2, offset: 4 }; // first file is 2, removed 4 items
            index_buf[..6].copy_from_slice(&zero_index.marshal());
            // Remove the four next indices by overwriting
            let tail = index_buf[(INDEX_ENTRY_SIZE as usize * 5)..].to_vec();
            index_buf[INDEX_ENTRY_SIZE as usize..INDEX_ENTRY_SIZE as usize + tail.len()].copy_from_slice(&tail);
            index_file.write_all_at(&index_buf, 0).unwrap();
            // Need to truncate the moved index items
            index_file.set_len(INDEX_ENTRY_SIZE * (1 + 2)).unwrap();
        }
        // Now open again
        let check_present = |num_deleted: u64| {
            let f = open(&dir, name, 40, true);
            f.dump_index(0, 100);
            // It should allow writing item 6 (the Go test ignores the result: on the second
            // pass the item is already present and the append is rejected)
            let _ = f.append(num_deleted + 2, &get_chunk(20, 0x99));
            // It should be fine to fetch 4,5,6
            assert_eq!(f.retrieve(num_deleted).unwrap(), get_chunk(20, 0xbb));
            assert_eq!(f.retrieve(num_deleted + 1).unwrap(), get_chunk(20, 0xaa));
            assert_eq!(f.retrieve(num_deleted + 2).unwrap(), get_chunk(20, 0x99));
            // It should error at 0, 1,2,3
            // (unsigned wrap-around as in Go: the loop is empty when num_deleted < 10)
            let mut i = num_deleted - 1;
            while i > num_deleted.wrapping_sub(10) {
                assert!(f.retrieve(i).is_err(), "expected err for {i}");
                i -= 1;
            }
        };
        check_present(4);
        // Now, let's pretend we have deleted 1M items
        {
            let p = dir.join(format!("{name}.ridx"));
            let index_file = OpenOptions::new().read(true).write(true).open(&p).unwrap();
            let mut index_buf = vec![0u8; 3 * INDEX_ENTRY_SIZE as usize];
            read_at_full(&index_file, &mut index_buf, 0).unwrap();
            // [ file = 2, offset = 1M ] at index zero
            let zero_index = IndexEntry { filenum: 2, offset: 1_000_000 };
            index_buf[..6].copy_from_slice(&zero_index.marshal());
            index_file.write_all_at(&index_buf, 0).unwrap();
        }
        check_present(1_000_000);
    }

    /// TestAppendTruncateParallel: Append/truncate operations are not racy.
    #[test]
    fn append_truncate_parallel() {
        let dir = tmp();
        let f = Arc::new(open(&dir, "tmp", 8, true));
        let fill = |mark: u64| mark.to_le_bytes().to_vec();
        for _ in 0..5000 {
            f.truncate(0).unwrap();
            let data0 = fill(0);
            f.append(0, &data0).unwrap();
            let data1 = fill(1);
            let (f1, f2) = (f.clone(), f.clone());
            let t1 = std::thread::spawn(move || {
                let _ = f1.truncate(0);
            });
            let t2 = std::thread::spawn(move || {
                let _ = f2.append(1, &data1);
            });
            t1.join().unwrap();
            t2.join().unwrap();
            if let Ok(have) = f.retrieve(0) {
                assert_eq!(have, data0);
            }
        }
    }

    /// Compressed tables round trip and use the snappy block format.
    #[test]
    fn compressed_roundtrip() {
        let dir = tmp();
        let f = open(&dir, "snap", 1000, false);
        for x in 0..20u64 {
            f.append(x, &get_chunk(200, x as u8)).unwrap();
        }
        for x in 0..20u64 {
            assert_eq!(f.retrieve(x).unwrap(), get_chunk(200, x as u8));
            let raw = f.retrieve_raw(x).unwrap();
            assert!(raw.len() < 200, "item {x} is stored compressed");
        }
        assert!(dir.join("snap.cidx").exists() && dir.join("snap.0000.cdat").exists());
    }
}
