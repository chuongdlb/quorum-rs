//! Port of `core/rawdb/accessors_metadata.go`: database version, chain config and the
//! unclean shutdown markers.

use std::time::{SystemTime, UNIX_EPOCH};

use quorum_common::Hash;
use quorum_params::ChainConfig;
use quorum_rlp::{self as rlp, Decodable, Encodable};

use super::crit;
use super::schema::*;
use crate::{Error, KeyValueReader, KeyValueWriter, Result};

/// Go `ReadDatabaseVersion`: the version number of the database.
pub fn read_database_version(db: &dyn KeyValueReader) -> Option<u64> {
    let enc = db.get(DATABASE_VERSION_KEY).unwrap_or_default();
    if enc.is_empty() {
        return None;
    }
    rlp::decode::<u64>(&enc).ok()
}

/// Go `WriteDatabaseVersion`.
pub fn write_database_version(db: &dyn KeyValueWriter, version: u64) {
    if let Err(e) = db.put(DATABASE_VERSION_KEY, &rlp::encode(&version)) {
        crit("Failed to store the database version", &e);
    }
}

/// Go `ReadChainConfig`: the consensus settings based on the given genesis hash.
pub fn read_chain_config(db: &dyn KeyValueReader, hash: &Hash) -> Option<ChainConfig> {
    let data = db.get(&config_key(hash)).unwrap_or_default();
    if data.is_empty() {
        return None;
    }
    match serde_json::from_slice::<ChainConfig>(&data) {
        Ok(c) => Some(c),
        Err(e) => {
            eprintln!("ERROR Invalid chain config JSON hash={hash} err={e}");
            None
        }
    }
}

/// Go `WriteChainConfig`: writes the chain config settings (compact JSON) to the database.
/// A `None` config is ignored.
pub fn write_chain_config(db: &dyn KeyValueWriter, hash: &Hash, cfg: Option<&ChainConfig>) {
    let Some(cfg) = cfg else { return };
    let data = match serde_json::to_vec(cfg) {
        Ok(d) => d,
        Err(e) => {
            crit("Failed to JSON encode chain config", &Error::other(e.to_string()));
        }
    };
    if let Err(e) = db.put(&config_key(hash), &data) {
        crit("Failed to store chain config", &e);
    }
}

/// Go `crashList`: a list of unclean-shutdown-markers, for rlp-encoding to the database.
#[derive(Default)]
struct CrashList {
    /// how many ucs have we deleted
    discarded: u64,
    /// unix timestamps of the 10 latest unclean shutdowns
    recent: Vec<u64>,
}

impl Encodable for CrashList {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        rlp::encode_list(out, |o| {
            self.discarded.rlp_append(o);
            rlp::encode_list(o, |o| self.recent.iter().for_each(|t| t.rlp_append(o)));
        });
    }
}

impl Decodable for CrashList {
    fn rlp_decode(buf: &mut &[u8]) -> rlp::Result<Self> {
        let mut l = rlp::ListDecoder::new_for::<Self>(buf)?;
        let discarded = l.next()?;
        let recent = rlp::decode_vec::<u64>(l.buf())?;
        l.finish()?;
        Ok(CrashList { discarded, recent })
    }
}

/// Go `crashesToKeep`.
const CRASHES_TO_KEEP: usize = 10;

fn decode_crash_list(data: &[u8]) -> rlp::Result<CrashList> {
    rlp::decode::<CrashList>(data)
}

/// Go `PushUncleanShutdownMarker`: appends a new unclean shutdown marker and returns the
/// previous data: a list of timestamps and a count of how many old unclean shutdowns have
/// been discarded.
pub fn push_unclean_shutdown_marker<D: KeyValueReader + KeyValueWriter + ?Sized>(db: &D) -> Result<(Vec<u64>, u64)> {
    let mut unclean = CrashList::default();
    // Read old data
    match db.get(UNCLEAN_SHUTDOWN_KEY) {
        Err(e) => eprintln!("WARN  Error reading unclean shutdown markers error={e}"),
        Ok(data) => match decode_crash_list(&data) {
            Ok(l) => unclean = l,
            Err(e) => return Err(Error::other(e.to_string())),
        },
    }
    let discarded = unclean.discarded;
    let previous = unclean.recent.clone();
    // Add a new (but cap it)
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    unclean.recent.push(now);
    let count = unclean.recent.len();
    if count > CRASHES_TO_KEEP + 1 {
        let num_del = count - (CRASHES_TO_KEEP + 1);
        unclean.recent.drain(..num_del);
        unclean.discarded += num_del as u64;
    }
    // And save it again
    if let Err(e) = db.put(UNCLEAN_SHUTDOWN_KEY, &rlp::encode(&unclean)) {
        eprintln!("WARN  Failed to write unclean-shutdown marker err={e}");
        return Err(e);
    }
    Ok((previous, discarded))
}

/// Go `PopUncleanShutdownMarker`: removes the last unclean shutdown marker.
pub fn pop_unclean_shutdown_marker<D: KeyValueReader + KeyValueWriter + ?Sized>(db: &D) {
    let mut unclean = CrashList::default();
    // Read old data
    match db.get(UNCLEAN_SHUTDOWN_KEY) {
        Err(e) => eprintln!("WARN  Error reading unclean shutdown markers error={e}"),
        Ok(data) => match decode_crash_list(&data) {
            Ok(l) => unclean = l,
            Err(e) => eprintln!("ERROR Error decoding unclean shutdown markers error={e}"),
        },
    }
    unclean.recent.pop();
    if let Err(e) = db.put(UNCLEAN_SHUTDOWN_KEY, &rlp::encode(&unclean)) {
        eprintln!("WARN  Failed to clear unclean-shutdown marker err={e}");
    }
}
