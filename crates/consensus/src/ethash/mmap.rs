//! A minimal memory map (Go `edsrzf/mmap-go`) of ethash dump files.

use std::fs::File;
use std::io;

/// A mapped file. Unmapped (and the file closed) on drop, like the Go finalizers.
pub struct Mmap {
    ptr: *mut u8,
    len: usize,
    _file: File,
}

// SAFETY: the mapping is plain memory; readers only take shared slices, the single writer
// (cache/dataset generation) holds the only reference.
unsafe impl Send for Mmap {}
unsafe impl Sync for Mmap {}

impl Mmap {
    /// `mmap.Map(file, RDONLY|RDWR, 0)`
    pub fn map(file: File, write: bool) -> io::Result<Mmap> {
        use std::os::unix::io::AsRawFd;
        let len = file.metadata()?.len() as usize;
        if len == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "mmap: file is empty"));
        }
        let (prot, flags) = if write { (libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED) } else { (libc::PROT_READ, libc::MAP_SHARED) };
        // SAFETY: a fresh mapping of an open file descriptor; the result is checked.
        let ptr = unsafe { libc::mmap(std::ptr::null_mut(), len, prot, flags, file.as_raw_fd(), 0) };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Mmap { ptr: ptr as *mut u8, len, _file: file })
    }

    /// `mem.Lock()`
    pub fn lock(&self) -> io::Result<()> {
        // SAFETY: the range is the mapping.
        if unsafe { libc::mlock(self.ptr as *const libc::c_void, self.len) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// The `[]uint32` view of the mapping (the mapping is page aligned).
    pub fn words(&self) -> &[u32] {
        // SAFETY: page aligned, `len / 4` complete words inside the mapping.
        unsafe { std::slice::from_raw_parts(self.ptr as *const u32, self.len / 4) }
    }

    pub fn words_mut(&mut self) -> &mut [u32] {
        // SAFETY: as `words`, and `&mut self` is the only access.
        unsafe { std::slice::from_raw_parts_mut(self.ptr as *mut u32, self.len / 4) }
    }
}

impl Drop for Mmap {
    fn drop(&mut self) {
        // SAFETY: unmaps exactly what `map` mapped.
        unsafe {
            libc::munmap(self.ptr as *mut libc::c_void, self.len);
        }
    }
}
