//! Raw bindings to `leveldb/shim/shim.cc` plus the snappy hooks the C++ side calls back.
#![allow(non_camel_case_types)]

use std::os::raw::{c_char, c_int, c_void};

#[repr(C)]
pub struct qldb {
    _p: [u8; 0],
}
#[repr(C)]
pub struct qldb_iter {
    _p: [u8; 0],
}

extern "C" {
    pub fn qldb_free(p: *mut c_void);
    pub fn qldb_open(
        path: *const c_char,
        block_cache_bytes: usize,
        write_buffer_bytes: usize,
        max_open_files: c_int,
        bloom_bits: c_int,
        external_lock: c_int,
        out: *mut *mut qldb,
        msg: *mut *mut c_char,
    ) -> c_int;
    pub fn qldb_repair(path: *const c_char, msg: *mut *mut c_char) -> c_int;
    pub fn qldb_close(db: *mut qldb);
    pub fn qldb_get(
        db: *mut qldb,
        k: *const u8,
        klen: usize,
        code: *mut c_int,
        msg: *mut *mut c_char,
    ) -> *mut c_void;
    pub fn qldb_str_data(s: *mut c_void) -> *const u8;
    pub fn qldb_str_len(s: *mut c_void) -> usize;
    pub fn qldb_str_free(s: *mut c_void);
    pub fn qldb_has(
        db: *mut qldb,
        k: *const u8,
        klen: usize,
        found: *mut c_int,
        msg: *mut *mut c_char,
    ) -> c_int;
    pub fn qldb_put(
        db: *mut qldb,
        k: *const u8,
        klen: usize,
        v: *const u8,
        vlen: usize,
        msg: *mut *mut c_char,
    ) -> c_int;
    pub fn qldb_delete(db: *mut qldb, k: *const u8, klen: usize, msg: *mut *mut c_char) -> c_int;
    pub fn qldb_write(db: *mut qldb, rep: *const u8, len: usize, msg: *mut *mut c_char) -> c_int;
    pub fn qldb_iter_new(db: *mut qldb) -> *mut qldb_iter;
    pub fn qldb_iter_free(it: *mut qldb_iter);
    pub fn qldb_iter_seek(it: *mut qldb_iter, k: *const u8, klen: usize);
    pub fn qldb_iter_first(it: *mut qldb_iter);
    pub fn qldb_iter_next(it: *mut qldb_iter);
    pub fn qldb_iter_valid(it: *mut qldb_iter) -> c_int;
    pub fn qldb_iter_key(it: *mut qldb_iter, len: *mut usize) -> *const u8;
    pub fn qldb_iter_value(it: *mut qldb_iter, len: *mut usize) -> *const u8;
    pub fn qldb_iter_status(it: *mut qldb_iter, msg: *mut *mut c_char) -> c_int;
    pub fn qldb_iostats(db: *mut qldb, read: *mut u64, write: *mut u64);
    pub fn qldb_property(db: *mut qldb, name: *const c_char, len: *mut usize) -> *mut c_char;
    pub fn qldb_compact_range(
        db: *mut qldb,
        b: *const u8,
        blen: usize,
        e: *const u8,
        elen: usize,
    );
}

// ---- snappy hooks used by LevelDB's port layer (shim/snappy.h) ----

#[no_mangle]
pub extern "C" fn qldb_snappy_max_compressed_length(n: usize) -> usize {
    snap::raw::max_compress_len(n)
}

/// # Safety
/// `input` points to `n` readable bytes and `out` to `max_compress_len(n)` writable bytes.
#[no_mangle]
pub unsafe extern "C" fn qldb_snappy_compress(input: *const c_char, n: usize, out: *mut c_char) -> usize {
    let src = std::slice::from_raw_parts(input as *const u8, n);
    let dst = std::slice::from_raw_parts_mut(out as *mut u8, snap::raw::max_compress_len(n));
    // the buffer is sized by max_compress_len, so compression cannot fail
    snap::raw::Encoder::new().compress(src, dst).unwrap_or(0)
}

/// # Safety
/// `input` points to `n` readable bytes, `result` is writable.
#[no_mangle]
pub unsafe extern "C" fn qldb_snappy_uncompressed_length(
    input: *const c_char,
    n: usize,
    result: *mut usize,
) -> c_int {
    let src = std::slice::from_raw_parts(input as *const u8, n);
    match snap::raw::decompress_len(src) {
        Ok(l) => {
            *result = l;
            1
        }
        Err(_) => 0,
    }
}

/// # Safety
/// `out` must have room for the length reported by `qldb_snappy_uncompressed_length`.
#[no_mangle]
pub unsafe extern "C" fn qldb_snappy_uncompress(input: *const c_char, n: usize, out: *mut c_char) -> c_int {
    let src = std::slice::from_raw_parts(input as *const u8, n);
    let len = match snap::raw::decompress_len(src) {
        Ok(l) => l,
        Err(_) => return 0,
    };
    let dst = std::slice::from_raw_parts_mut(out as *mut u8, len);
    match snap::raw::Decoder::new().decompress(src, dst) {
        Ok(_) => 1,
        Err(_) => 0,
    }
}
