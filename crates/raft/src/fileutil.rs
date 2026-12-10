//! `pkg/fileutil` and `pkg/ioutil` helpers used by the WAL and the snapshotter.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::path::Path;

pub const PRIVATE_FILE_MODE: u32 = 0o600;
pub const PRIVATE_DIR_MODE: u32 = 0o700;

/// `fileutil.ErrLocked`
pub fn err_locked() -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, "fileutil: file already locked")
}

pub fn is_err_locked(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::WouldBlock && e.to_string() == "fileutil: file already locked"
}

fn flock(f: &File, op: i32) -> io::Result<()> {
    loop {
        let r = unsafe { libc::flock(f.as_raw_fd(), op) };
        if r == 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

fn open(path: &Path, write_only: bool, read_write: bool, create: bool, mode: u32) -> io::Result<File> {
    let mut o = OpenOptions::new();
    if read_write {
        o.read(true).write(true);
    } else if write_only {
        o.write(true);
    } else {
        o.read(true);
    }
    if create {
        o.create(true);
    }
    o.mode(mode);
    o.open(path)
}

/// `fileutil.LockFile(path, flag, perm)`: opens and takes a blocking exclusive flock.
pub fn lock_file(path: &Path, write_only: bool, read_write: bool, create: bool, mode: u32) -> io::Result<File> {
    let f = open(path, write_only, read_write, create, mode)?;
    flock(&f, libc::LOCK_EX)?;
    Ok(f)
}

/// `fileutil.TryLockFile`: non blocking, `ErrLocked` when held elsewhere.
pub fn try_lock_file(path: &Path, write_only: bool, read_write: bool, create: bool, mode: u32) -> io::Result<File> {
    let f = open(path, write_only, read_write, create, mode)?;
    match flock(&f, libc::LOCK_EX | libc::LOCK_NB) {
        Ok(()) => Ok(f),
        Err(e) if e.raw_os_error() == Some(libc::EWOULDBLOCK) => Err(err_locked()),
        Err(e) => Err(e),
    }
}

/// `fileutil.Fsync` (macOS: `F_FULLFSYNC`).
pub fn fsync(f: &File) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        let r = unsafe { libc::fcntl(f.as_raw_fd(), libc::F_FULLFSYNC) };
        if r == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        f.sync_all()
    }
}

/// `fileutil.Fdatasync`
pub fn fdatasync(f: &File) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        fsync(f)
    }
    #[cfg(not(target_os = "macos"))]
    {
        f.sync_data()
    }
}

/// `fileutil.Preallocate(f, size, extendFile)`.
pub fn preallocate(f: &mut File, size: i64, extend: bool) -> io::Result<()> {
    if size == 0 {
        return Ok(());
    }
    if extend {
        prealloc_extend(f, size)
    } else {
        prealloc_fixed(f, size)
    }
}

#[cfg(target_os = "macos")]
fn prealloc_fixed(f: &File, size: i64) -> io::Result<()> {
    let mut fstore = libc::fstore_t {
        fst_flags: libc::F_ALLOCATEALL,
        fst_posmode: libc::F_PEOFPOSMODE,
        fst_offset: 0,
        fst_length: size,
        fst_bytesalloc: 0,
    };
    let r = unsafe { libc::fcntl(f.as_raw_fd(), libc::F_PREALLOCATE, &mut fstore as *mut _) };
    if r != -1 {
        return Ok(());
    }
    let e = io::Error::last_os_error();
    match e.raw_os_error() {
        Some(libc::ENOTSUP) => Ok(()),
        Some(libc::EINVAL) => {
            // enough blocks may already be allocated
            use std::os::unix::fs::MetadataExt;
            let md = f.metadata()?;
            if (md.blocks() as i64) * 512 >= size {
                Ok(())
            } else {
                Err(e)
            }
        }
        _ => Err(e),
    }
}

#[cfg(target_os = "macos")]
fn prealloc_extend(f: &mut File, size: i64) -> io::Result<()> {
    prealloc_fixed(f, size)?;
    prealloc_extend_trunc(f, size)
}

#[cfg(target_os = "linux")]
fn prealloc_fixed(f: &File, size: i64) -> io::Result<()> {
    let r = unsafe { libc::fallocate(f.as_raw_fd(), libc::FALLOC_FL_KEEP_SIZE, 0, size) };
    if r == 0 {
        return Ok(());
    }
    let e = io::Error::last_os_error();
    if e.raw_os_error() == Some(libc::ENOTSUP) {
        return Ok(());
    }
    Err(e)
}

#[cfg(target_os = "linux")]
fn prealloc_extend(f: &mut File, size: i64) -> io::Result<()> {
    let r = unsafe { libc::fallocate(f.as_raw_fd(), 0, 0, size) };
    if r == 0 {
        return Ok(());
    }
    let e = io::Error::last_os_error();
    match e.raw_os_error() {
        Some(libc::ENOTSUP) | Some(libc::EINTR) => prealloc_extend_trunc(f, size),
        _ => Err(e),
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn prealloc_fixed(_f: &File, _size: i64) -> io::Result<()> {
    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn prealloc_extend(f: &mut File, size: i64) -> io::Result<()> {
    prealloc_extend_trunc(f, size)
}

/// `preallocExtendTrunc`: extends the file to `size` bytes, keeping the current offset.
pub fn prealloc_extend_trunc(f: &mut File, size: i64) -> io::Result<()> {
    let cur = f.seek(SeekFrom::Current(0))?;
    f.seek(SeekFrom::End(size))?;
    f.seek(SeekFrom::Start(cur))?;
    f.set_len(size as u64)
}

/// `fileutil.ZeroToEnd`: truncates at the current offset and re-extends with zeros.
pub fn zero_to_end(f: &mut File) -> io::Result<()> {
    let off = f.seek(SeekFrom::Current(0))?;
    let lenf = f.seek(SeekFrom::End(0))?;
    f.set_len(off)?;
    preallocate(f, lenf as i64, true)?;
    f.seek(SeekFrom::Start(off))?;
    Ok(())
}

/// `fileutil.ReadDir`: sorted names.
pub fn read_dir(path: &Path) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for e in std::fs::read_dir(path)? {
        names.push(e?.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    Ok(names)
}

pub fn exist(path: &Path) -> bool {
    std::fs::metadata(path).is_ok()
}

/// `fileutil.TouchDirAll`
pub fn touch_dir_all(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().recursive(true).mode(PRIVATE_DIR_MODE).create(dir)?;
    let f = dir.join(".touch");
    let mut o = OpenOptions::new();
    o.write(true).create(true).truncate(true).mode(PRIVATE_FILE_MODE);
    o.open(&f)?;
    std::fs::remove_file(&f)
}

/// `fileutil.CreateDirAll`: the directory must end up empty.
pub fn create_dir_all(dir: &Path) -> io::Result<()> {
    touch_dir_all(dir)?;
    let ns = read_dir(dir)?;
    if !ns.is_empty() {
        return Err(io::Error::new(io::ErrorKind::Other, format!("expected {:?} to be empty, got {:?}", dir, ns)));
    }
    Ok(())
}

/// `ioutil.WriteAndSyncFile`
pub fn write_and_sync_file(path: &Path, data: &[u8], mode: u32) -> io::Result<()> {
    let mut o = OpenOptions::new();
    o.write(true).create(true).truncate(true).mode(mode);
    let mut f = o.open(path)?;
    f.write_all(data)?;
    fsync(&f)
}

/// `ioutil.PageWriter`: buffers writes and only issues page aligned writes (except on flush).
pub struct PageWriter<W: Write> {
    w: W,
    page_offset: usize,
    page_bytes: usize,
    buffered: usize,
    buf: Vec<u8>,
    watermark: usize,
}

const DEFAULT_BUFFER_BYTES: usize = 128 * 1024;

impl<W: Write> PageWriter<W> {
    pub fn new(w: W, page_bytes: usize, page_offset: usize) -> PageWriter<W> {
        PageWriter {
            w,
            page_offset,
            page_bytes,
            buffered: 0,
            buf: vec![0u8; DEFAULT_BUFFER_BYTES + page_bytes],
            watermark: DEFAULT_BUFFER_BYTES,
        }
    }

    pub fn get_ref(&self) -> &W {
        &self.w
    }

    pub fn get_mut(&mut self) -> &mut W {
        &mut self.w
    }

    pub fn write(&mut self, p: &[u8]) -> io::Result<usize> {
        let mut p = p;
        let mut n = 0;
        loop {
            if p.len() + self.buffered <= self.watermark {
                self.buf[self.buffered..self.buffered + p.len()].copy_from_slice(p);
                self.buffered += p.len();
                return Ok(n + p.len());
            }
            // complete the slack page in the buffer if unaligned
            let mut slack = self.page_bytes - ((self.page_offset + self.buffered) % self.page_bytes);
            if slack != self.page_bytes {
                let partial = slack > p.len();
                if partial {
                    slack = p.len();
                }
                self.buf[self.buffered..self.buffered + slack].copy_from_slice(&p[..slack]);
                self.buffered += slack;
                n += slack;
                p = &p[slack..];
                if partial {
                    return Ok(n);
                }
            }
            // buffer contents are now page aligned; clear out
            self.flush()?;
            // directly write all complete pages without copying
            if p.len() > self.page_bytes {
                let pages = p.len() / self.page_bytes;
                self.w.write_all(&p[..pages * self.page_bytes])?;
                n += pages * self.page_bytes;
                p = &p[pages * self.page_bytes..];
            }
            // write the remaining tail to the buffer (tail recursion of the Go code)
        }
    }

    pub fn flush(&mut self) -> io::Result<()> {
        if self.buffered == 0 {
            return Ok(());
        }
        self.w.write_all(&self.buf[..self.buffered])?;
        self.page_offset = (self.page_offset + self.buffered) % self.page_bytes;
        self.buffered = 0;
        Ok(())
    }
}

/// Reads exactly `buf.len()` bytes; `Ok(false)` when EOF is hit before the first byte
/// (Go's `io.EOF`), an `UnexpectedEof` error when it is hit mid way.
pub fn read_full<R: Read>(r: &mut R, buf: &mut [u8]) -> io::Result<bool> {
    let mut got = 0;
    while got < buf.len() {
        match r.read(&mut buf[got..]) {
            Ok(0) => {
                if got == 0 {
                    return Ok(false);
                }
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
            }
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}
