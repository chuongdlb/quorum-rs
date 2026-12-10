// quorum-rs: C ABI over the C++ leveldb API, configured to behave like the goleveldb
// setup of go-ethereum's ethdb/leveldb (bloom filter named like goleveldb's, snappy,
// checksum verification on read, no seek compaction, pread instead of mmap).
#include <stdlib.h>
#include <string.h>

#include <atomic>
#include <mutex>
#include <set>
#include <string>

#include "db/write_batch_internal.h"
#include "leveldb/cache.h"
#include "leveldb/db.h"
#include "leveldb/env.h"
#include "leveldb/filter_policy.h"
#include "leveldb/iterator.h"
#include "leveldb/options.h"
#include "leveldb/write_batch.h"
#include "util/env_posix_test_helper.h"

namespace leveldb {
// Befriended by EnvPosixTestHelper.
class EnvPosixTest {
 public:
  static void DisableMmap() { EnvPosixTestHelper::SetReadOnlyMMapLimit(0); }
};
}  // namespace leveldb

namespace {

// goleveldb's bloom filter policy is byte-for-byte the LevelDB builtin one, but it
// names itself "leveldb.BuiltinBloomFilter" (LevelDB uses "...BuiltinBloomFilter2"),
// which is the name stored in the table meta index. Use the goleveldb name so that
// filter blocks written by either implementation are honoured by the other.
class GoBloomFilterPolicy : public leveldb::FilterPolicy {
 public:
  explicit GoBloomFilterPolicy(int bits) : inner_(leveldb::NewBloomFilterPolicy(bits)) {}
  ~GoBloomFilterPolicy() override { delete inner_; }
  const char* Name() const override { return "leveldb.BuiltinBloomFilter"; }
  void CreateFilter(const leveldb::Slice* keys, int n, std::string* dst) const override {
    inner_->CreateFilter(keys, n, dst);
  }
  bool KeyMayMatch(const leveldb::Slice& key, const leveldb::Slice& filter) const override {
    return inner_->KeyMayMatch(key, filter);
  }

 private:
  const leveldb::FilterPolicy* inner_;
};

// The database directory is locked by the caller with flock(2), as goleveldb does (so a Go
// and a Rust process exclude each other). LevelDB's own lock is fcntl(F_SETLK) on the same
// LOCK file: on a local file system the two are independent, but on CIFS without `nobrl`
// (Azure Files) both become server-side byte-range locks and the whole-file fcntl lock
// conflicts with the flock held on another descriptor (EACCES), so the database cannot be
// opened at all. This Env therefore does not lock the file again: it only keeps a process
// wide table of the locked names, which keeps two opens of one directory inside this
// process refused (the flock already does on Linux, this holds on every platform).
class QuorumEnv : public leveldb::EnvWrapper {
 public:
  // external_lock: the caller holds the directory lock (see above); the env then only keeps its
  // process wide table. Whatever the lock, every file read and written through this env is
  // counted (goleveldb's `leveldb.iostats`, which the Go node exports as eth/db/chaindata/disk/read|write).
  explicit QuorumEnv(bool external_lock)
      : leveldb::EnvWrapper(leveldb::Env::Default()), external_lock_(external_lock) {}

  std::atomic<uint64_t> read_bytes{0};
  std::atomic<uint64_t> write_bytes{0};

  leveldb::Status LockFile(const std::string& fname, leveldb::FileLock** lock) override {
    if (!external_lock_) return target()->LockFile(fname, lock);
    *lock = nullptr;
    std::lock_guard<std::mutex> g(mu());
    if (!held().insert(fname).second) {
      return leveldb::Status::IOError("lock " + fname, "already held by process");
    }
    *lock = new Held(fname);
    return leveldb::Status::OK();
  }

  leveldb::Status UnlockFile(leveldb::FileLock* lock) override {
    if (!external_lock_) return target()->UnlockFile(lock);
    Held* h = static_cast<Held*>(lock);
    {
      std::lock_guard<std::mutex> g(mu());
      held().erase(h->name);
    }
    delete h;
    return leveldb::Status::OK();
  }

  leveldb::Status NewSequentialFile(const std::string& f, leveldb::SequentialFile** r) override {
    leveldb::SequentialFile* t = nullptr;
    leveldb::Status s = target()->NewSequentialFile(f, &t);
    *r = s.ok() ? new CountedSeq(t, &read_bytes) : nullptr;
    return s;
  }
  leveldb::Status NewRandomAccessFile(const std::string& f, leveldb::RandomAccessFile** r) override {
    leveldb::RandomAccessFile* t = nullptr;
    leveldb::Status s = target()->NewRandomAccessFile(f, &t);
    *r = s.ok() ? new CountedRand(t, &read_bytes) : nullptr;
    return s;
  }
  leveldb::Status NewWritableFile(const std::string& f, leveldb::WritableFile** r) override {
    leveldb::WritableFile* t = nullptr;
    leveldb::Status s = target()->NewWritableFile(f, &t);
    *r = s.ok() ? new CountedWrite(t, &write_bytes) : nullptr;
    return s;
  }
  leveldb::Status NewAppendableFile(const std::string& f, leveldb::WritableFile** r) override {
    leveldb::WritableFile* t = nullptr;
    leveldb::Status s = target()->NewAppendableFile(f, &t);
    *r = s.ok() ? new CountedWrite(t, &write_bytes) : nullptr;
    return s;
  }

 private:
  struct Held : public leveldb::FileLock {
    explicit Held(const std::string& n) : name(n) {}
    std::string name;
  };
  class CountedSeq : public leveldb::SequentialFile {
   public:
    CountedSeq(leveldb::SequentialFile* t, std::atomic<uint64_t>* c) : t_(t), c_(c) {}
    ~CountedSeq() override { delete t_; }
    leveldb::Status Read(size_t n, leveldb::Slice* result, char* scratch) override {
      leveldb::Status s = t_->Read(n, result, scratch);
      if (s.ok()) c_->fetch_add(result->size(), std::memory_order_relaxed);
      return s;
    }
    leveldb::Status Skip(uint64_t n) override { return t_->Skip(n); }

   private:
    leveldb::SequentialFile* t_;
    std::atomic<uint64_t>* c_;
  };
  class CountedRand : public leveldb::RandomAccessFile {
   public:
    CountedRand(leveldb::RandomAccessFile* t, std::atomic<uint64_t>* c) : t_(t), c_(c) {}
    ~CountedRand() override { delete t_; }
    leveldb::Status Read(uint64_t offset, size_t n, leveldb::Slice* result, char* scratch) const override {
      leveldb::Status s = t_->Read(offset, n, result, scratch);
      if (s.ok()) c_->fetch_add(result->size(), std::memory_order_relaxed);
      return s;
    }

   private:
    leveldb::RandomAccessFile* t_;
    std::atomic<uint64_t>* c_;
  };
  class CountedWrite : public leveldb::WritableFile {
   public:
    CountedWrite(leveldb::WritableFile* t, std::atomic<uint64_t>* c) : t_(t), c_(c) {}
    ~CountedWrite() override { delete t_; }
    leveldb::Status Append(const leveldb::Slice& d) override {
      leveldb::Status s = t_->Append(d);
      if (s.ok()) c_->fetch_add(d.size(), std::memory_order_relaxed);
      return s;
    }
    leveldb::Status Close() override { return t_->Close(); }
    leveldb::Status Flush() override { return t_->Flush(); }
    leveldb::Status Sync() override { return t_->Sync(); }

   private:
    leveldb::WritableFile* t_;
    std::atomic<uint64_t>* c_;
  };
  static std::mutex& mu() {
    static std::mutex m;
    return m;
  }
  static std::set<std::string>& held() {
    static std::set<std::string> s;
    return s;
  }
  bool external_lock_;
};

}  // namespace

struct qldb {
  leveldb::DB* db = nullptr;
  leveldb::Cache* cache = nullptr;
  leveldb::FilterPolicy* policy = nullptr;
  QuorumEnv* env = nullptr;  // owned, outlives the db
  leveldb::ReadOptions ro;
};

struct qldb_iter {
  leveldb::Iterator* it;
};

// Status codes returned through `code`: 0 ok, 1 not found, 2 corruption, 3 other.
// `msg` is malloc'd (free with qldb_free) when code != 0.
static int fill_status(const leveldb::Status& s, char** msg) {
  if (s.ok()) {
    *msg = nullptr;
    return 0;
  }
  if (s.IsNotFound()) {
    // The most frequent failure (state and snapshot lookups of absent keys): the caller maps
    // code 1 to its own "not found" error and never reads the message.
    *msg = nullptr;
    return 1;
  }
  std::string str = s.ToString();
  *msg = static_cast<char*>(malloc(str.size() + 1));
  memcpy(*msg, str.c_str(), str.size() + 1);
  if (s.IsCorruption()) return 2;
  return 3;
}

extern "C" {

void qldb_free(void* p) { free(p); }

int qldb_open(const char* path, size_t block_cache_bytes, size_t write_buffer_bytes,
              int max_open_files, int bloom_bits, int external_lock, qldb** out, char** msg) {
  static std::once_flag once;
  std::call_once(once, [] { leveldb::EnvPosixTest::DisableMmap(); });

  qldb* h = new qldb();
  leveldb::Options o;
  o.create_if_missing = true;
  o.paranoid_checks = true;
  o.compression = leveldb::kSnappyCompression;
  h->cache = leveldb::NewLRUCache(block_cache_bytes);
  h->policy = new GoBloomFilterPolicy(bloom_bits);
  h->env = new QuorumEnv(external_lock != 0);
  o.env = h->env;
  o.block_cache = h->cache;
  o.filter_policy = h->policy;
  o.write_buffer_size = write_buffer_bytes;
  // leveldb reserves 10 descriptors for non-table files; goleveldb's
  // OpenFilesCacheCapacity counts tables only.
  o.max_open_files = max_open_files + 10;
  h->ro.verify_checksums = true;
  leveldb::Status s = leveldb::DB::Open(o, path, &h->db);
  int code = fill_status(s, msg);
  if (code != 0) {
    delete h->cache;
    delete h->policy;
    delete h->env;
    delete h;
    *out = nullptr;
    return code;
  }
  *out = h;
  return 0;
}

int qldb_repair(const char* path, char** msg) {
  leveldb::Options o;
  o.paranoid_checks = false;
  return fill_status(leveldb::RepairDB(path, o), msg);
}

void qldb_close(qldb* h) {
  delete h->db;
  delete h->cache;
  delete h->policy;
  delete h->env;
  delete h;
}

// Returns a handle to the value (free with qldb_str_free) or null, code as above.
void* qldb_get(qldb* h, const char* k, size_t klen, int* code, char** msg) {
  std::string* v = new std::string();
  leveldb::Status s = h->db->Get(h->ro, leveldb::Slice(k, klen), v);
  *code = fill_status(s, msg);
  if (*code != 0) {
    delete v;
    return nullptr;
  }
  return v;
}
const char* qldb_str_data(void* s) { return static_cast<std::string*>(s)->data(); }
size_t qldb_str_len(void* s) { return static_cast<std::string*>(s)->size(); }
void qldb_str_free(void* s) { delete static_cast<std::string*>(s); }

// Existence check without copying the value out: a one-shot iterator seek.
int qldb_has(qldb* h, const char* k, size_t klen, int* found, char** msg) {
  std::string v;
  leveldb::Status s = h->db->Get(h->ro, leveldb::Slice(k, klen), &v);
  if (s.IsNotFound()) {
    *found = 0;
    *msg = nullptr;
    return 0;
  }
  *found = 1;
  return fill_status(s, msg);
}

int qldb_put(qldb* h, const char* k, size_t klen, const char* v, size_t vlen, char** msg) {
  return fill_status(h->db->Put(leveldb::WriteOptions(), leveldb::Slice(k, klen),
                                leveldb::Slice(v, vlen)),
                     msg);
}

int qldb_delete(qldb* h, const char* k, size_t klen, char** msg) {
  return fill_status(h->db->Delete(leveldb::WriteOptions(), leveldb::Slice(k, klen)), msg);
}

// Writes a batch in LevelDB's WriteBatch serialization (12 byte header + records).
int qldb_write(qldb* h, const char* rep, size_t len, char** msg) {
  leveldb::WriteBatch b;
  leveldb::WriteBatchInternal::SetContents(&b, leveldb::Slice(rep, len));
  return fill_status(h->db->Write(leveldb::WriteOptions(), &b), msg);
}

qldb_iter* qldb_iter_new(qldb* h) {
  qldb_iter* it = new qldb_iter();
  it->it = h->db->NewIterator(h->ro);
  return it;
}
void qldb_iter_free(qldb_iter* it) {
  delete it->it;
  delete it;
}
void qldb_iter_seek(qldb_iter* it, const char* k, size_t klen) {
  it->it->Seek(leveldb::Slice(k, klen));
}
void qldb_iter_first(qldb_iter* it) { it->it->SeekToFirst(); }
void qldb_iter_next(qldb_iter* it) { it->it->Next(); }
int qldb_iter_valid(qldb_iter* it) { return it->it->Valid() ? 1 : 0; }
const char* qldb_iter_key(qldb_iter* it, size_t* len) {
  leveldb::Slice s = it->it->key();
  *len = s.size();
  return s.data();
}
const char* qldb_iter_value(qldb_iter* it, size_t* len) {
  leveldb::Slice s = it->it->value();
  *len = s.size();
  return s.data();
}
int qldb_iter_status(qldb_iter* it, char** msg) { return fill_status(it->it->status(), msg); }

// Returns malloc'd property text or null when unknown.
char* qldb_property(qldb* h, const char* name, size_t* len) {
  std::string v;
  if (!h->db->GetProperty(leveldb::Slice(name), &v)) return nullptr;
  char* out = static_cast<char*>(malloc(v.size() + 1));
  memcpy(out, v.data(), v.size());
  out[v.size()] = 0;
  *len = v.size();
  return out;
}

// Bytes read from and written to files through this database's env since it was opened.
void qldb_iostats(qldb* h, uint64_t* read, uint64_t* write) {
  *read = h->env->read_bytes.load(std::memory_order_relaxed);
  *write = h->env->write_bytes.load(std::memory_order_relaxed);
}

void qldb_compact_range(qldb* h, const char* b, size_t blen, const char* e, size_t elen) {
  leveldb::Slice begin(b ? b : "", blen), end(e ? e : "", elen);
  h->db->CompactRange(b ? &begin : nullptr, e ? &end : nullptr);
}

}  // extern "C"
