//! `quorum-raft-state`: the goleveldb database holding the index of the last applied raft
//! entry (`raft/persistence.go`). The key `applied` maps to 8 little endian bytes, written
//! without fsync.

use quorum_ethdb::leveldb::{LevelDb, Options};
use quorum_ethdb::{Closer, Error, KeyValueReader, KeyValueWriter};
use std::path::Path;

const APPLIED_DB_KEY: &[u8] = b"applied";

pub struct RaftState {
    db: LevelDb,
}

impl RaftState {
    /// `openQuorumRaftDb`: the file cache and the block cache are disabled (-1 in goleveldb);
    /// a corrupted database is recovered by the leveldb layer.
    pub fn open(path: &Path) -> Result<RaftState, Error> {
        let o = Options {
            // OpenFilesCacheCapacity: -1 and BlockCacheCapacity: -1 mean "disabled"
            open_files_cache_capacity: 0,
            block_cache_capacity: 0,
            ..Options::default()
        };
        Ok(RaftState { db: LevelDb::open_with(path, &o)? })
    }

    /// `loadAppliedIndex`: 0 when nothing was persisted yet.
    pub fn load_applied_index(&self) -> Result<u64, Error> {
        match self.db.get(APPLIED_DB_KEY) {
            Ok(d) => {
                if d.len() < 8 {
                    // Go would panic on a short value (binary.LittleEndian.Uint64)
                    return Err(Error::Other(format!("applied index value has {} bytes", d.len())));
                }
                Ok(u64::from_le_bytes(d[..8].try_into().unwrap()))
            }
            Err(e) if e.is_not_found() => Ok(0),
            Err(e) => Err(e),
        }
    }

    /// `writeAppliedIndex` (no fsync).
    pub fn write_applied_index(&self, index: u64) -> Result<(), Error> {
        self.db.put(APPLIED_DB_KEY, &index.to_le_bytes())
    }

    pub fn close(&self) -> Result<(), Error> {
        self.db.close()
    }
}
