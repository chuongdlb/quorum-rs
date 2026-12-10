//! Port of etcd `wal` (v3.3.13): the write ahead log of the raft state.
//!
//! Record framing, CRC chaining, segment naming, preallocation and torn write handling follow
//! the Go package so that a log written by one implementation is read by the other.
//! Differences: the file pipeline preallocates the next segment synchronously at cut time (Go
//! does it in a goroutine and leaves a `N.tmp` file in the directory while running; here no
//! temporary file survives a cut), and `Open` always opens in write mode (read mode is
//! `open_for_read`).

use crate::crc32c;
use crate::fileutil::{self, PageWriter};
use crate::pb::{self, Entry, HardState, Record, WalSnapshot};
use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};

pub const METADATA_TYPE: i64 = 1;
pub const ENTRY_TYPE: i64 = 2;
pub const STATE_TYPE: i64 = 3;
pub const CRC_TYPE: i64 = 4;
pub const SNAPSHOT_TYPE: i64 = 5;

const MIN_SECTOR_SIZE: i64 = 512;
const WAL_PAGE_BYTES: usize = 8 * MIN_SECTOR_SIZE as usize;
const FRAME_SIZE_BYTES: i64 = 8;

/// `wal.SegmentSizeBytes`: preallocated size of each segment (64,000,000 by default). Exported
/// as in Go so that tests can use small segments.
pub static SEGMENT_SIZE_BYTES: AtomicI64 = AtomicI64::new(64 * 1000 * 1000);

fn segment_size() -> i64 {
    SEGMENT_SIZE_BYTES.load(Ordering::Relaxed)
}

#[derive(Debug)]
pub enum WalError {
    Io(io::Error),
    UnexpectedEof,
    MetadataConflict,
    FileNotFound,
    CrcMismatch,
    SnapshotMismatch,
    SnapshotNotFound,
    Pb(pb::PbError),
    Other(String),
}

impl std::fmt::Display for WalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WalError::Io(e) => write!(f, "{}", e),
            WalError::UnexpectedEof => write!(f, "unexpected EOF"),
            WalError::MetadataConflict => write!(f, "wal: conflicting metadata found"),
            WalError::FileNotFound => write!(f, "wal: file not found"),
            WalError::CrcMismatch => write!(f, "wal: crc mismatch"),
            WalError::SnapshotMismatch => write!(f, "wal: snapshot mismatch"),
            WalError::SnapshotNotFound => write!(f, "wal: snapshot not found"),
            WalError::Pb(e) => write!(f, "{}", e),
            WalError::Other(s) => write!(f, "{}", s),
        }
    }
}

impl std::error::Error for WalError {}

impl From<io::Error> for WalError {
    fn from(e: io::Error) -> WalError {
        WalError::Io(e)
    }
}

impl From<pb::PbError> for WalError {
    fn from(e: pb::PbError) -> WalError {
        WalError::Pb(e)
    }
}

pub type Result<T> = std::result::Result<T, WalError>;

// ---------------------------------------------------------------------------------------------
// names

pub fn wal_name(seq: u64, index: u64) -> String {
    format!("{:016x}-{:016x}.wal", seq, index)
}

/// `parseWalName`
pub fn parse_wal_name(s: &str) -> Option<(u64, u64)> {
    let stem = s.strip_suffix(".wal")?;
    let (a, b) = stem.split_once('-')?;
    if a.len() != 16 || b.len() != 16 {
        // Sscanf %016x accepts shorter digit strings too; etcd always writes 16
        if a.is_empty() || b.is_empty() || a.len() > 16 || b.len() > 16 {
            return None;
        }
    }
    let seq = u64::from_str_radix(a, 16).ok()?;
    let idx = u64::from_str_radix(b, 16).ok()?;
    Some((seq, idx))
}

/// `wal.Exist`: true when the directory exists and is not empty.
pub fn exist(dir: &Path) -> bool {
    match fileutil::read_dir(dir) {
        Ok(n) => !n.is_empty(),
        Err(_) => false,
    }
}

fn check_wal_names(names: Vec<String>) -> Vec<String> {
    names
        .into_iter()
        .filter(|n| {
            if parse_wal_name(n).is_none() {
                if !n.ends_with(".tmp") {
                    log::warn!("ignored file {} in wal", n);
                }
                false
            } else {
                true
            }
        })
        .collect()
}

fn read_wal_names(dir: &Path) -> Result<Vec<String>> {
    let names = fileutil::read_dir(dir)?;
    let w = check_wal_names(names);
    if w.is_empty() {
        return Err(WalError::FileNotFound);
    }
    Ok(w)
}

fn search_index(names: &[String], index: u64) -> Option<usize> {
    for i in (0..names.len()).rev() {
        let (_, cur) = parse_wal_name(&names[i]).expect("parse correct name should never fail");
        if index >= cur {
            return Some(i);
        }
    }
    None
}

fn is_valid_seq(names: &[String]) -> bool {
    let mut last = 0u64;
    for n in names {
        let (seq, _) = parse_wal_name(n).expect("parse correct name should never fail");
        if last != 0 && last != seq.wrapping_sub(1) {
            return false;
        }
        last = seq;
    }
    true
}

fn select_wal_files(dir: &Path, snap: WalSnapshot) -> Result<(Vec<String>, usize)> {
    let names = read_wal_names(dir)?;
    match search_index(&names, snap.index) {
        Some(i) if is_valid_seq(&names[i..]) => Ok((names, i)),
        _ => Err(WalError::FileNotFound),
    }
}

// ---------------------------------------------------------------------------------------------
// encoder

struct Encoder {
    bw: PageWriter<File>,
    crc: crc32c::Digest,
}

fn encode_frame_size(data_bytes: usize) -> (u64, usize) {
    let mut len_field = data_bytes as u64;
    let pad = (8 - (data_bytes % 8)) % 8;
    if pad != 0 {
        len_field |= ((0x80 | pad) as u64) << 56;
    }
    (len_field, pad)
}

impl Encoder {
    fn new(mut f: File, prev_crc: u32) -> io::Result<Encoder> {
        let offset = f.seek(SeekFrom::Current(0))? as usize;
        Ok(Encoder { bw: PageWriter::new(f, WAL_PAGE_BYTES, offset), crc: crc32c::Digest::new(prev_crc) })
    }

    fn encode(&mut self, rec: &mut Record) -> io::Result<()> {
        if let Some(d) = &rec.data {
            self.crc.write(d);
        }
        rec.crc = self.crc.sum32();
        let mut data = rec.marshal();
        let (len_field, pad) = encode_frame_size(data.len());
        self.bw.write(&len_field.to_le_bytes())?;
        if pad != 0 {
            data.extend(std::iter::repeat(0u8).take(pad));
        }
        self.bw.write(&data)?;
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.bw.flush()
    }
}

// ---------------------------------------------------------------------------------------------
// decoder

struct Decoder {
    brs: Vec<io::BufReader<File>>,
    last_valid_off: i64,
    crc: crc32c::Digest,
}

enum DecodeErr {
    Eof,
    Err(WalError),
}

impl Decoder {
    fn new(readers: Vec<File>) -> Decoder {
        Decoder {
            brs: readers.into_iter().map(io::BufReader::new).collect(),
            last_valid_off: 0,
            crc: crc32c::Digest::new(0),
        }
    }

    fn decode(&mut self) -> std::result::Result<Record, DecodeErr> {
        loop {
            if self.brs.is_empty() {
                return Err(DecodeErr::Eof);
            }
            let mut lb = [0u8; 8];
            let got = match read_up_to(&mut self.brs[0], &mut lb) {
                Ok(n) => n,
                Err(e) => return Err(DecodeErr::Err(e.into())),
            };
            if got == 0 || (got == 8 && i64::from_le_bytes(lb) == 0) {
                // end of file or preallocated space
                self.brs.remove(0);
                if self.brs.is_empty() {
                    return Err(DecodeErr::Eof);
                }
                self.last_valid_off = 0;
                continue;
            }
            if got < 8 {
                return Err(DecodeErr::Err(WalError::UnexpectedEof));
            }
            let l = i64::from_le_bytes(lb);
            let (rec_bytes, pad_bytes) = decode_frame_size(l);
            let mut data = vec![0u8; (rec_bytes + pad_bytes) as usize];
            match fileutil::read_full(&mut self.brs[0], &mut data) {
                Ok(true) => {}
                Ok(false) => return Err(DecodeErr::Err(WalError::UnexpectedEof)),
                Err(e) => return Err(DecodeErr::Err(e.into())),
            }
            let rec = match Record::unmarshal(&data[..rec_bytes as usize]) {
                Ok(r) => r,
                Err(e) => {
                    if self.is_torn_entry(&data) {
                        return Err(DecodeErr::Err(WalError::UnexpectedEof));
                    }
                    return Err(DecodeErr::Err(e.into()));
                }
            };
            // skip crc checking if the record type is crcType
            if rec.typ != CRC_TYPE {
                if let Some(d) = &rec.data {
                    self.crc.write(d);
                }
                if rec.crc != self.crc.sum32() {
                    if self.is_torn_entry(&data) {
                        return Err(DecodeErr::Err(WalError::UnexpectedEof));
                    }
                    return Err(DecodeErr::Err(WalError::CrcMismatch));
                }
            }
            self.last_valid_off += FRAME_SIZE_BYTES + rec_bytes + pad_bytes;
            return Ok(rec);
        }
    }

    fn is_torn_entry(&self, data: &[u8]) -> bool {
        if self.brs.len() != 1 {
            return false;
        }
        let mut file_off = self.last_valid_off + FRAME_SIZE_BYTES;
        let mut cur = 0usize;
        let mut chunks: Vec<&[u8]> = Vec::new();
        while cur < data.len() {
            let mut chunk_len = (MIN_SECTOR_SIZE - (file_off % MIN_SECTOR_SIZE)) as usize;
            if chunk_len > data.len() - cur {
                chunk_len = data.len() - cur;
            }
            chunks.push(&data[cur..cur + chunk_len]);
            file_off += chunk_len as i64;
            cur += chunk_len;
        }
        // if any data for a sector chunk is all 0, it's a torn write
        chunks.iter().any(|s| s.iter().all(|&b| b == 0))
    }

    fn update_crc(&mut self, prev: u32) {
        self.crc = crc32c::Digest::new(prev);
    }
}

fn read_up_to<R: io::Read>(r: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    let mut got = 0;
    while got < buf.len() {
        match r.read(&mut buf[got..]) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(got)
}

fn decode_frame_size(len_field: i64) -> (i64, i64) {
    let rec = (len_field as u64 & !(0xffu64 << 56)) as i64;
    let mut pad = 0;
    if len_field < 0 {
        pad = ((len_field as u64 >> 56) & 0x7) as i64;
    }
    (rec, pad)
}

// ---------------------------------------------------------------------------------------------
// WAL

/// `raft.MustSync`
pub fn must_sync(st: &HardState, prev: &HardState, ents_num: usize) -> bool {
    ents_num != 0 || st.vote != prev.vote || st.term != prev.term
}

pub fn is_empty_hard_state(st: &HardState) -> bool {
    st.term == 0 && st.vote == 0 && st.commit == 0
}

struct Locked {
    file: Option<File>, // None: read mode placeholder (Go nil)
    path: PathBuf,
}

/// A write ahead log. See the module documentation.
pub struct Wal {
    dir: PathBuf,
    dir_file: Option<File>,
    metadata: Option<Vec<u8>>,
    state: HardState,
    start: WalSnapshot,
    decoder: Option<Decoder>,
    enti: u64,
    encoder: Option<Encoder>,
    locks: Vec<Locked>,
    tmp_count: usize,
}

impl Wal {
    /// `wal.Create`: a WAL ready for appending; `metadata` is recorded at the head of each file.
    pub fn create(dir: &Path, metadata: Option<Vec<u8>>) -> Result<Wal> {
        if exist(dir) {
            return Err(WalError::Io(io::Error::from(io::ErrorKind::AlreadyExists)));
        }
        // keep a temporary directory so the initialisation appears atomic
        let mut tmp = clean(dir).into_os_string();
        tmp.push(".tmp");
        let tmpdir = PathBuf::from(tmp);
        if fileutil::exist(&tmpdir) {
            std::fs::remove_dir_all(&tmpdir)?;
        }
        fileutil::create_dir_all(&tmpdir)?;
        let p = tmpdir.join(wal_name(0, 0));
        let mut f = fileutil::lock_file(&p, true, false, true, fileutil::PRIVATE_FILE_MODE)?;
        f.seek(SeekFrom::End(0))?;
        fileutil::preallocate(&mut f, segment_size(), true)?;
        let mut w = Wal {
            dir: dir.to_path_buf(),
            dir_file: None,
            metadata: metadata.clone(),
            state: HardState::default(),
            start: WalSnapshot::default(),
            decoder: None,
            enti: 0,
            encoder: Some(Encoder::new(f.try_clone()?, 0)?),
            locks: vec![Locked { file: Some(f), path: p }],
            tmp_count: 0,
        };
        w.save_crc(0)?;
        w.encode(&mut Record { typ: METADATA_TYPE, crc: 0, data: metadata, ..Default::default() })?;
        w.save_snapshot(WalSnapshot::default())?;
        w.rename_wal(&tmpdir)?;
        // directory was renamed; sync the parent dir to persist the rename
        let parent = clean(dir);
        let parent = parent.parent().map(|p| if p.as_os_str().is_empty() { Path::new(".") } else { p }).unwrap_or(Path::new("."));
        let pdir = File::open(parent)?;
        fileutil::fsync(&pdir)?;
        Ok(w)
    }

    fn rename_wal(&mut self, tmpdir: &Path) -> Result<()> {
        // Go removes the target directory (Quorum creates it empty beforehand) and renames the
        // temporary one, holding the flocks (they follow the inode).
        let _ = std::fs::remove_dir_all(&self.dir);
        std::fs::rename(tmpdir, &self.dir)?;
        for l in &mut self.locks {
            if let Some(name) = l.path.file_name() {
                l.path = self.dir.join(name);
            }
        }
        self.dir_file = Some(File::open(&self.dir)?);
        Ok(())
    }

    /// `wal.Open`: opens the WAL at `snap` for reading; after `read_all` it is ready for
    /// appending. The snapshot should have been previously saved in the WAL.
    pub fn open(dir: &Path, snap: WalSnapshot) -> Result<Wal> {
        let mut w = Wal::open_at_index(dir, snap, true)?;
        w.dir_file = Some(File::open(&w.dir)?);
        Ok(w)
    }

    /// `wal.OpenForRead`: read only; no locks are taken and appending is not possible.
    pub fn open_for_read(dir: &Path, snap: WalSnapshot) -> Result<Wal> {
        Wal::open_at_index(dir, snap, false)
    }

    fn open_at_index(dir: &Path, snap: WalSnapshot, write: bool) -> Result<Wal> {
        let (names, idx) = select_wal_files(dir, snap)?;
        let mut readers = Vec::new();
        let mut locks = Vec::new();
        for name in &names[idx..] {
            let p = dir.join(name);
            if write {
                let f = fileutil::try_lock_file(&p, false, true, false, fileutil::PRIVATE_FILE_MODE)?;
                readers.push(f.try_clone()?);
                locks.push(Locked { file: Some(f), path: p });
            } else {
                let f = std::fs::OpenOptions::new().read(true).open(&p)?;
                readers.push(f);
                locks.push(Locked { file: None, path: p });
            }
        }
        let w = Wal {
            dir: dir.to_path_buf(),
            dir_file: None,
            metadata: None,
            state: HardState::default(),
            start: snap,
            decoder: Some(Decoder::new(readers)),
            enti: 0,
            encoder: None,
            locks,
            tmp_count: 0,
        };
        Ok(w)
    }

    fn tail_file(&mut self) -> Option<&mut File> {
        self.locks.last_mut().and_then(|l| l.file.as_mut())
    }

    fn has_tail(&self) -> bool {
        self.locks.last().map(|l| l.file.is_some()).unwrap_or(false)
    }

    /// `ReadAll`: reads out the records after the snapshot given to `open`. In write mode all
    /// records must be read before appending.
    pub fn read_all(&mut self) -> Result<(Option<Vec<u8>>, HardState, Vec<Entry>)> {
        let mut decoder = self.decoder.take().ok_or_else(|| WalError::Other("wal: not open for reading".into()))?;
        let mut metadata: Option<Vec<u8>> = None;
        let mut state = HardState::default();
        let mut ents: Vec<Entry> = Vec::new();
        let mut matched = false;
        let mut final_err: Option<WalError> = None;
        loop {
            let rec = match decoder.decode() {
                Ok(r) => r,
                Err(DecodeErr::Eof) => break,
                Err(DecodeErr::Err(e)) => {
                    final_err = Some(e);
                    break;
                }
            };
            match rec.typ {
                ENTRY_TYPE => {
                    let e = Entry::unmarshal(rec.data.as_deref().unwrap_or(&[]))
                        .map_err(|e| WalError::Other(format!("unmarshal should never fail ({})", e)))?;
                    if e.index > self.start.index {
                        let keep = (e.index - self.start.index - 1) as usize;
                        if keep > ents.len() {
                            return Err(WalError::Other(format!(
                                "slice bounds out of range [:{}] with capacity {}",
                                keep,
                                ents.len()
                            )));
                        }
                        ents.truncate(keep);
                        ents.push(e.clone());
                    }
                    self.enti = e.index;
                }
                STATE_TYPE => {
                    state = HardState::unmarshal(rec.data.as_deref().unwrap_or(&[]))
                        .map_err(|e| WalError::Other(format!("unmarshal should never fail ({})", e)))?;
                }
                METADATA_TYPE => {
                    let d = rec.data.clone();
                    // Go: `metadata != nil && !bytes.Equal(metadata, rec.Data)` (nil == empty)
                    if let Some(m) = &metadata {
                        if m.as_slice() != d.as_deref().unwrap_or(&[]) {
                            return Err(WalError::MetadataConflict);
                        }
                    }
                    metadata = d;
                }
                CRC_TYPE => {
                    let crc = decoder.crc.sum32();
                    // current crc of decoder must match the crc of the record; 0 is not matched
                    // since the decoder is a new one at this case
                    if crc != 0 && rec.crc != crc {
                        return Err(WalError::CrcMismatch);
                    }
                    decoder.update_crc(rec.crc);
                }
                SNAPSHOT_TYPE => {
                    let snap = WalSnapshot::unmarshal(rec.data.as_deref().unwrap_or(&[]))
                        .map_err(|e| WalError::Other(format!("unmarshal should never fail ({})", e)))?;
                    if snap.index == self.start.index {
                        if snap.term != self.start.term {
                            return Err(WalError::SnapshotMismatch);
                        }
                        matched = true;
                    }
                }
                t => return Err(WalError::Other(format!("unexpected block type {}", t))),
            }
        }

        if !self.has_tail() {
            // read mode: the last record may be a partially written one
            match final_err {
                None | Some(WalError::UnexpectedEof) => {}
                Some(e) => return Err(e),
            }
        } else {
            // write mode: must read all entries
            if let Some(e) = final_err {
                return Err(e);
            }
            // decodeRecord returns io.EOF when it detects a zero record, but this zero record
            // may be followed by non zero records from a torn write; zero them out.
            let off = decoder.last_valid_off;
            let tail = self.tail_file().unwrap();
            tail.seek(SeekFrom::Start(off as u64))?;
            fileutil::zero_to_end(tail)?;
        }

        let err = if !matched { Some(WalError::SnapshotNotFound) } else { None };

        self.start = WalSnapshot::default();
        self.metadata = metadata.clone();

        if self.has_tail() {
            // create encoder (chain crc with the decoder), enable appending
            let f = self.tail_file().unwrap().try_clone()?;
            self.encoder = Some(Encoder::new(f, decoder.crc.sum32())?);
        }
        if let Some(e) = err {
            return Err(e);
        }
        Ok((metadata, state, ents))
    }

    fn encode(&mut self, rec: &mut Record) -> io::Result<()> {
        self.encoder.as_mut().expect("wal is not writable").encode(rec)
    }

    fn save_crc(&mut self, prev: u32) -> io::Result<()> {
        self.encode(&mut Record { typ: CRC_TYPE, crc: prev, data: None, ..Default::default() })
    }

    fn sync(&mut self) -> io::Result<()> {
        if let Some(e) = &mut self.encoder {
            e.flush()?;
        }
        if let Some(f) = self.tail_file() {
            let start = std::time::Instant::now();
            let r = fileutil::fdatasync(f);
            let d = start.elapsed();
            if d > std::time::Duration::from_secs(1) {
                log::warn!("sync duration of {:?}, expected less than 1s", d);
            }
            return r;
        }
        Ok(())
    }

    fn seq(&self) -> u64 {
        match self.locks.last() {
            None => 0,
            Some(l) => {
                let name = l.path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                parse_wal_name(name).map(|(s, _)| s).unwrap_or_else(|| panic!("bad wal name {}", name))
            }
        }
    }

    /// `cut`: closes the current file and creates a new one ready to append.
    fn cut(&mut self) -> Result<()> {
        // close old wal file; truncate to avoid wasting space if an early cut
        let off = self.tail_file().unwrap().seek(SeekFrom::Current(0))?;
        self.tail_file().unwrap().set_len(off)?;
        self.sync()?;

        let fpath = self.dir.join(wal_name(self.seq() + 1, self.enti + 1));

        // allocate the next segment as `N.tmp` (preallocated)
        let tmp_path = self.dir.join(format!("{}.tmp", self.tmp_count % 2));
        let mut new_tail = fileutil::lock_file(&tmp_path, true, false, true, fileutil::PRIVATE_FILE_MODE)?;
        fileutil::preallocate(&mut new_tail, segment_size(), true)?;
        self.tmp_count += 1;

        // update writer and save the previous crc
        self.locks.push(Locked { file: Some(new_tail), path: tmp_path.clone() });
        let prev_crc = self.encoder.as_ref().unwrap().crc.sum32();
        let f = self.tail_file().unwrap().try_clone()?;
        self.encoder = Some(Encoder::new(f, prev_crc)?);
        self.save_crc(prev_crc)?;
        let md = self.metadata.clone();
        self.encode(&mut Record { typ: METADATA_TYPE, crc: 0, data: md, ..Default::default() })?;
        let st = self.state;
        self.save_state(&st)?;
        // atomically move the temp wal file to a wal file
        self.sync()?;

        let off = self.tail_file().unwrap().seek(SeekFrom::Current(0))?;

        std::fs::rename(&tmp_path, &fpath)?;
        if let Some(d) = &self.dir_file {
            fileutil::fsync(d)?;
        }

        // reopen the new tail with its new path so names match the wal file name format
        let last = self.locks.len() - 1;
        // close (unlock): the encoder holds a duplicate of the descriptor, drop it first
        let crc_after = self.encoder.as_ref().unwrap().crc.sum32();
        self.encoder = None;
        self.locks[last].file = None;
        let mut nt = fileutil::lock_file(&fpath, true, false, false, fileutil::PRIVATE_FILE_MODE)?;
        nt.seek(SeekFrom::Start(off))?;
        self.locks[last] = Locked { file: Some(nt), path: fpath.clone() };

        let f = self.tail_file().unwrap().try_clone()?;
        self.encoder = Some(Encoder::new(f, crc_after)?);
        log::info!("segmented wal file {} is created", fpath.display());
        Ok(())
    }

    /// `ReleaseLockTo`: releases the locks of files with a smaller index than `index`, except
    /// the largest one among them.
    pub fn release_lock_to(&mut self, index: u64) -> Result<()> {
        if self.locks.is_empty() {
            return Ok(());
        }
        let mut smaller: isize = 0;
        let mut found = false;
        for (i, l) in self.locks.iter().enumerate() {
            let name = l.path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let (_, lock_index) = parse_wal_name(name).ok_or_else(|| WalError::Other("bad wal name".into()))?;
            if lock_index >= index {
                smaller = i as isize - 1;
                found = true;
                break;
            }
        }
        if !found {
            smaller = self.locks.len() as isize - 1;
        }
        if smaller <= 0 {
            return Ok(());
        }
        self.locks.drain(0..smaller as usize);
        Ok(())
    }

    /// `Close`: syncs the tail and releases all locks.
    pub fn close(&mut self) -> Result<()> {
        if self.has_tail() {
            self.sync()?;
        }
        self.locks.clear();
        // the encoder holds a duplicate of the tail descriptor: drop it so the flock is released
        self.encoder = None;
        self.decoder = None;
        self.dir_file = None;
        Ok(())
    }

    fn save_entry(&mut self, e: &Entry) -> io::Result<()> {
        let b = e.marshal();
        self.encode(&mut Record { typ: ENTRY_TYPE, crc: 0, data: Some(b), ..Default::default() })?;
        self.enti = e.index;
        Ok(())
    }

    fn save_state(&mut self, s: &HardState) -> io::Result<()> {
        if is_empty_hard_state(s) {
            return Ok(());
        }
        self.state = *s;
        let b = s.marshal();
        self.encode(&mut Record { typ: STATE_TYPE, crc: 0, data: Some(b), ..Default::default() })
    }

    /// `Save`: appends the entries and the hard state, syncing when raft requires it.
    pub fn save(&mut self, st: &HardState, ents: &[Entry]) -> Result<()> {
        if is_empty_hard_state(st) && ents.is_empty() {
            return Ok(());
        }
        let must = must_sync(st, &self.state, ents.len());
        for e in ents {
            self.save_entry(e)?;
        }
        self.save_state(st)?;
        let cur = self.tail_file().unwrap().seek(SeekFrom::Current(0))? as i64;
        if cur < segment_size() {
            if must {
                self.sync()?;
            }
            return Ok(());
        }
        self.cut()
    }

    /// `SaveSnapshot`
    pub fn save_snapshot(&mut self, e: WalSnapshot) -> Result<()> {
        let b = e.marshal();
        self.encode(&mut Record { typ: SNAPSHOT_TYPE, crc: 0, data: Some(b), ..Default::default() })?;
        // update enti only when the snapshot is ahead of the last index
        if self.enti < e.index {
            self.enti = e.index;
        }
        self.sync()?;
        Ok(())
    }

    /// Index of the last entry saved to the WAL.
    pub fn last_index(&self) -> u64 {
        self.enti
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

impl Drop for Wal {
    fn drop(&mut self) {
        // Go requires Close; flush buffered records so that dropping does not lose them
        if self.has_tail() {
            let _ = self.sync();
        }
    }
}

/// `Verify`: reads through the WAL (read mode) and checks that it is not corrupted.
pub fn verify(dir: &Path, snap: WalSnapshot) -> Result<()> {
    let (names, idx) = select_wal_files(dir, snap)?;
    let mut readers = Vec::new();
    for n in &names[idx..] {
        readers.push(std::fs::OpenOptions::new().read(true).open(dir.join(n))?);
    }
    let mut decoder = Decoder::new(readers);
    let mut metadata: Option<Vec<u8>> = None;
    let mut matched = false;
    let err = loop {
        let rec = match decoder.decode() {
            Ok(r) => r,
            Err(DecodeErr::Eof) => break None,
            Err(DecodeErr::Err(e)) => break Some(e),
        };
        match rec.typ {
            METADATA_TYPE => {
                if let Some(m) = &metadata {
                    if m.as_slice() != rec.data.as_deref().unwrap_or(&[]) {
                        return Err(WalError::MetadataConflict);
                    }
                }
                metadata = rec.data;
            }
            CRC_TYPE => {
                let crc = decoder.crc.sum32();
                if crc != 0 && rec.crc != crc {
                    return Err(WalError::CrcMismatch);
                }
                decoder.update_crc(rec.crc);
            }
            SNAPSHOT_TYPE => {
                let s = WalSnapshot::unmarshal(rec.data.as_deref().unwrap_or(&[]))?;
                if s.index == snap.index {
                    if s.term != snap.term {
                        return Err(WalError::SnapshotMismatch);
                    }
                    matched = true;
                }
            }
            ENTRY_TYPE | STATE_TYPE => {}
            t => return Err(WalError::Other(format!("unexpected block type {}", t))),
        }
    };
    match err {
        None | Some(WalError::UnexpectedEof) => {}
        Some(e) => return Err(e),
    }
    if !matched {
        return Err(WalError::SnapshotNotFound);
    }
    Ok(())
}

/// Reads every record of every segment (from the first), validating the CRC chain. Test and
/// diagnostics helper: no snapshot selection, no locking.
pub fn read_records(dir: &Path) -> Result<Vec<Record>> {
    let names = read_wal_names(dir)?;
    let mut readers = Vec::new();
    for n in &names {
        readers.push(std::fs::OpenOptions::new().read(true).open(dir.join(n))?);
    }
    let mut decoder = Decoder::new(readers);
    let mut out = Vec::new();
    loop {
        match decoder.decode() {
            Ok(rec) => {
                if rec.typ == CRC_TYPE {
                    let crc = decoder.crc.sum32();
                    if crc != 0 && rec.crc != crc {
                        return Err(WalError::CrcMismatch);
                    }
                    decoder.update_crc(rec.crc);
                }
                out.push(rec);
            }
            Err(DecodeErr::Eof) => return Ok(out),
            Err(DecodeErr::Err(e)) => return Err(e),
        }
    }
}

/// `filepath.Clean` for the simple paths used here (collapses `.`/trailing separators only).
fn clean(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        if c.as_os_str() == "." && p.components().count() > 1 {
            continue;
        }
        out.push(c);
    }
    out
}

#[allow(dead_code)]
fn _unused(_: &mut dyn Write) {}
