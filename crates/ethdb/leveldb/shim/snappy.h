// quorum-rs: minimal snappy API used by leveldb's port_stdcxx.h, implemented by the
// Rust `snap` crate (see src/leveldb/ffi.rs).
#ifndef QUORUM_SHIM_SNAPPY_H_
#define QUORUM_SHIM_SNAPPY_H_

#include <stddef.h>

extern "C" {
size_t qldb_snappy_max_compressed_length(size_t n);
size_t qldb_snappy_compress(const char* input, size_t n, char* out);
int qldb_snappy_uncompressed_length(const char* input, size_t n, size_t* result);
int qldb_snappy_uncompress(const char* input, size_t n, char* out);
}

namespace snappy {
inline size_t MaxCompressedLength(size_t n) { return qldb_snappy_max_compressed_length(n); }
inline void RawCompress(const char* input, size_t n, char* compressed, size_t* compressed_length) {
  *compressed_length = qldb_snappy_compress(input, n, compressed);
}
inline bool GetUncompressedLength(const char* input, size_t n, size_t* result) {
  return qldb_snappy_uncompressed_length(input, n, result) != 0;
}
inline bool RawUncompress(const char* compressed, size_t n, char* uncompressed) {
  return qldb_snappy_uncompress(compressed, n, uncompressed) != 0;
}
}  // namespace snappy

#endif
