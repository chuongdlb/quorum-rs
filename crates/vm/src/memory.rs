//! Port of `core/vm/memory.go`.

use crate::common::copy_padded;
use quorum_common::U256;

/// Memory implements a simple memory model for the ethereum virtual machine.
#[derive(Debug, Default)]
pub struct Memory {
    store: Vec<u8>,
    pub last_gas_cost: u64,
}

impl Memory {
    pub fn new() -> Self {
        Memory { store: Vec::new(), last_gas_cost: 0 }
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
                // Big expansion of a small memory: `vec![0; n]` is a zeroed allocation, the OS
                // hands out lazily mapped zero pages, so memory that is never written does not
                // count towards the RSS and costs no page faults (static_Call1MB1024Calldepth
                // expands 1024 nested frames by 1 MiB each). Growing a big memory in place
                // (W2b) keeps using `resize`.
                let mut store = vec![0u8; size as usize];
                store[..self.store.len()].copy_from_slice(&self.store);
                self.store = store;
            } else {
                self.store.resize(size as usize, 0);
            }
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
