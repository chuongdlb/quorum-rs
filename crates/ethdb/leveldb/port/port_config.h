// quorum-rs: hand written replacement for the CMake generated port_config.h.
#ifndef STORAGE_LEVELDB_PORT_PORT_CONFIG_H_
#define STORAGE_LEVELDB_PORT_PORT_CONFIG_H_

#if defined(__linux__)
#define HAVE_FDATASYNC 1
#define HAVE_FULLFSYNC 0
#elif defined(__APPLE__)
#define HAVE_FDATASYNC 0
#define HAVE_FULLFSYNC 1
#else
#define HAVE_FDATASYNC 0
#define HAVE_FULLFSYNC 0
#endif

// No external crc32c library: leveldb's portable implementation is used.
#define HAVE_CRC32C 0

// Snappy is provided by shim/snappy.h which forwards to the Rust `snap` crate.
#define HAVE_SNAPPY 1

#if defined(__BIG_ENDIAN__) || (defined(__BYTE_ORDER__) && __BYTE_ORDER__ == __ORDER_BIG_ENDIAN__)
#define LEVELDB_IS_BIG_ENDIAN 1
#else
#define LEVELDB_IS_BIG_ENDIAN 0
#endif

#endif  // STORAGE_LEVELDB_PORT_PORT_CONFIG_H_
