//! Port of `core/vm/memory.go`.

use crate::common::copy_padded;
use quorum_common::U256;

/// The backing bytes of a [`Memory`]: a `Vec`, or for a big first expansion an anonymous mapping.
///
/// `vec![0; n]` is not lazy everywhere: libmalloc (macOS) clears `calloc` blocks of this size
/// itself, which touches every page (600 frames of 1 MB measured 598 MB resident). A fresh
/// anonymous mapping is zero filled by the OS on first touch, so memory that is never written costs
/// neither RSS nor page faults (static_Call1MB1024Calldepth expands 1024 nested frames by 1 MB each
/// and only writes a few bytes of each).
///
/// `ptr`/`len` always describe the live bytes (`Deref`), whichever owns them.
pub struct Store {
    ptr: *mut u8,
    len: usize,
    vec: Vec<u8>,
    /// the capacity of the mapping when `vec` is not the owner (0: `vec` owns the bytes)
    map_cap: usize,
}

// SAFETY: the store owns its bytes exclusively (a `Vec` or a private anonymous mapping).
unsafe impl Send for Store {}
unsafe impl Sync for Store {}

const PAGE: usize = 16384;

impl Store {
    fn new() -> Store {
        Store { ptr: std::ptr::NonNull::<u8>::dangling().as_ptr(), len: 0, vec: Vec::new(), map_cap: 0 }
    }

    /// A zeroed store of `size` bytes whose first bytes are `old`, backed by an anonymous mapping
    /// (`None` when the mapping fails).
    fn mapped(size: usize, old: &[u8]) -> Option<Store> {
        let cap = size.div_ceil(PAGE) * PAGE;
        // SAFETY: a fresh private anonymous mapping, checked for failure.
        let ptr = unsafe { libc::mmap(std::ptr::null_mut(), cap, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANON, -1, 0) };
        if ptr == libc::MAP_FAILED {
            return None;
        }
        let ptr = ptr as *mut u8;
        // SAFETY: `old.len() <= size <= cap`
        unsafe { std::ptr::copy_nonoverlapping(old.as_ptr(), ptr, old.len()) };
        Some(Store { ptr, len: size, vec: Vec::new(), map_cap: cap })
    }

    /// Grows to `size` bytes (zero filled).
    fn grow(&mut self, size: usize) {
        if self.map_cap != 0 {
            if size <= self.map_cap {
                // the bytes beyond `len` were never written: still zero
                self.len = size;
                return;
            }
            // outgrown the mapping: continue in a Vec
            let mut v = Vec::with_capacity(size);
            v.extend_from_slice(&self[..]);
            v.resize(size, 0);
            *self = Store::from_vec(v);
            return;
        }
        self.vec.resize(size, 0);
        self.ptr = self.vec.as_mut_ptr();
        self.len = self.vec.len();
    }

    fn from_vec(mut vec: Vec<u8>) -> Store {
        Store { ptr: vec.as_mut_ptr(), len: vec.len(), vec, map_cap: 0 }
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        if self.map_cap != 0 {
            // SAFETY: unmaps the mapping `mapped` created
            unsafe { libc::munmap(self.ptr as *mut libc::c_void, self.map_cap) };
        }
    }
}

impl std::ops::Deref for Store {
    type Target = [u8];
    #[inline(always)]
    fn deref(&self) -> &[u8] {
        // SAFETY: `ptr..ptr+len` is owned by the store (or dangling with len 0)
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl std::ops::DerefMut for Store {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: as in `deref`, and `&mut self` is exclusive
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }
}

impl Default for Store {
    fn default() -> Store {
        Store::new()
    }
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Store(len={})", self.len)
    }
}

/// Memory implements a simple memory model for the ethereum virtual machine.
#[derive(Debug, Default)]
pub struct Memory {
    store: Store,
    pub last_gas_cost: u64,
}

impl Memory {
    pub fn new() -> Self {
        Memory { store: Store::new(), last_gas_cost: 0 }
    }

    /// Set sets offset + size to value. The store must have been resized beforehand.
    #[inline]
    pub fn set(&mut self, offset: u64, size: u64, value: &[u8]) {
        // It's possible the offset is greater than 0 and size equals 0. This is because
        // the calcMemSize (common.go) could potentially return 0 when size is zero (NO-OP)
        if size > 0 {
            // length of store may never be less than offset + size.
            // The store should be resized PRIOR to setting the memory
            if offset + size > self.store.len() as u64 {
                panic!("invalid memory: store empty");
            }
            let n = value.len().min(size as usize);
            self.store[offset as usize..offset as usize + n].copy_from_slice(&value[..n]);
        }
    }

    /// Sets `size` bytes at `offset` to `data[start..]` zero padded, i.e.
    /// `Set(offset, size, getData(data, start, size))` without the temporary allocation.
    #[inline]
    pub fn set_padded(&mut self, offset: u64, size: u64, data: &[u8], start: u64) {
        if size > 0 {
            if offset + size > self.store.len() as u64 {
                panic!("invalid memory: store empty");
            }
            copy_padded(data, start, &mut self.store[offset as usize..(offset + size) as usize]);
        }
    }

    /// Set32 sets the 32 bytes starting at offset to the value of val, left-padded with zeroes to
    /// 32 bytes.
    #[inline]
    pub fn set32(&mut self, offset: u64, val: &U256) {
        // length of store may never be less than offset + size.
        // The store should be resized PRIOR to setting the memory
        if offset + 32 > self.store.len() as u64 {
            panic!("invalid memory: store empty");
        }
        self.store[offset as usize..offset as usize + 32].copy_from_slice(&val.to_be_bytes::<32>());
    }

    /// Resize resizes the memory to size
    #[inline]
    pub fn resize(&mut self, size: u64) {
        if (self.store.len() as u64) < size {
            if self.store.len() <= 4096 && size >= 65536 {
                // Big expansion of a small memory: a lazily zeroed mapping (see `Store`). Growing a
                // big memory in place (W2b) keeps using `resize`.
                if let Some(store) = Store::mapped(size as usize, &self.store) {
                    self.store = store;
                    return;
                }
            }
            self.store.grow(size as usize);
        }
    }

    /// GetCopy returns offset + size as a new slice
    pub fn get_copy(&self, offset: u64, size: u64) -> Vec<u8> {
        if size == 0 {
            return Vec::new();
        }
        if (self.store.len() as u64) > offset {
            return self.store[offset as usize..(offset + size) as usize].to_vec();
        }
        Vec::new()
    }

    /// GetPtr returns the offset + size
    #[inline]
    pub fn get_ptr(&self, offset: u64, size: u64) -> &[u8] {
        if size == 0 {
            return &[];
        }
        if (self.store.len() as u64) > offset {
            return &self.store[offset as usize..(offset + size) as usize];
        }
        &[]
    }

    /// Byte store access used by MSTORE8.
    #[inline]
    pub fn set_byte(&mut self, offset: u64, b: u8) {
        self.store[offset as usize] = b;
    }

    /// Len returns the length of the backing slice
    #[inline(always)]
    pub fn len(&self) -> usize {
        self.store.len()
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.store.is_empty()
    }

    /// Data returns the backing slice
    #[inline]
    pub fn data(&self) -> &[u8] {
        &self.store
    }
}
