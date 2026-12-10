//! Port of `core/state/snapshot/journal.go`: persisting the snapshot (the generator progress
//! and the in-memory diff layers) across restarts. The formats are byte compatible with Go.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::channel;
use std::sync::Arc;
use std::time::Instant;

use quorum_common::Hash;
use quorum_ethdb::rawdb;
use quorum_ethdb::{KeyValueStore, KeyValueWriter};
use quorum_rlp::{decode_vec, encode_list, Decodable, Encodable, ListDecoder, Stream};
use quorum_trie::{Database as TrieDatabase, FastCache};

use crate::difflayer::DiffLayer;
use crate::disklayer::{DiskInner, DiskLayer, Pending};
use crate::error::{Error, Result};
use crate::generate::GeneratorStats;
use crate::snapshot::Layer;

/// Go `journalVersion`: the version of the journal format. Increase it whenever the journal
/// format changes (the older journal is discarded by the newer client).
pub(crate) const JOURNAL_VERSION: u64 = 0;

/// Go `journalGenerator`: a disk layer entry containing the generator progress marker.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct JournalGenerator {
    /// Indicator that whether the database was in progress of being wiped. It's deprecated but
    /// kept for backward compatibility.
    pub wiping: bool,
    /// Whether the generator finished creating the snapshot
    pub done: bool,
    pub marker: Vec<u8>,
    pub accounts: u64,
    pub slots: u64,
    pub storage: u64,
}

impl Encodable for JournalGenerator {
    fn rlp_append(&self, out: &mut Vec<u8>) {
        encode_list(out, |o| {
            self.wiping.rlp_append(o);
            self.done.rlp_append(o);
            self.marker.rlp_append(o);
            self.accounts.rlp_append(o);
            self.slots.rlp_append(o);
            self.storage.rlp_append(o);
        });
    }
}

impl Decodable for JournalGenerator {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let mut l = ListDecoder::new_for::<Self>(buf)?;
        let wiping = l.field::<bool, Self>("Wiping")?;
        let done = l.field::<bool, Self>("Done")?;
        let marker = l.field::<Vec<u8>, Self>("Marker")?;
        let accounts = l.field::<u64, Self>("Accounts")?;
        let slots = l.field::<u64, Self>("Slots")?;
        let storage = l.field::<u64, Self>("Storage")?;
        l.finish_for::<Self>()?;
        Ok(JournalGenerator { wiping, done, marker, accounts, slots, storage })
    }

    fn rlp_type_name() -> std::borrow::Cow<'static, str> {
        "snapshot.journalGenerator".into()
    }
}

/// Go `journalDestruct`: an account deletion entry in a diffLayer's disk journal.
struct JournalDestruct {
    hash: Hash,
}

impl Decodable for JournalDestruct {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let mut l = ListDecoder::new_for::<Self>(buf)?;
        let hash = l.field::<Hash, Self>("Hash")?;
        l.finish_for::<Self>()?;
        Ok(JournalDestruct { hash })
    }
    fn rlp_type_name() -> std::borrow::Cow<'static, str> {
        "snapshot.journalDestruct".into()
    }
}

/// Go `journalAccount`: an account entry in a diffLayer's disk journal.
struct JournalAccount {
    hash: Hash,
    blob: Vec<u8>,
}

impl Decodable for JournalAccount {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let mut l = ListDecoder::new_for::<Self>(buf)?;
        let hash = l.field::<Hash, Self>("Hash")?;
        let blob = l.field::<Vec<u8>, Self>("Blob")?;
        l.finish_for::<Self>()?;
        Ok(JournalAccount { hash, blob })
    }
    fn rlp_type_name() -> std::borrow::Cow<'static, str> {
        "snapshot.journalAccount".into()
    }
}

/// Go `journalStorage`: an account's storage map in a diffLayer's disk journal.
struct JournalStorage {
    hash: Hash,
    keys: Vec<Hash>,
    vals: Vec<Vec<u8>>,
}

impl Decodable for JournalStorage {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        let mut l = ListDecoder::new_for::<Self>(buf)?;
        let hash = l.field::<Hash, Self>("Hash")?;
        let keys = l.next_vec::<Hash>().map_err(|e| e.with_context(|| ".Keys".to_string()))?;
        let vals = l.next_vec::<Vec<u8>>().map_err(|e| e.with_context(|| ".Vals".to_string()))?;
        l.finish_for::<Self>()?;
        Ok(JournalStorage { hash, keys, vals })
    }
    fn rlp_type_name() -> std::borrow::Cow<'static, str> {
        "snapshot.journalStorage".into()
    }
}

/// A list of journal entries as one RLP list (Go `[]journalX`).
struct List<T>(Vec<T>);

impl<T: Decodable> Decodable for List<T> {
    fn rlp_decode(buf: &mut &[u8]) -> quorum_rlp::Result<Self> {
        decode_vec::<T>(buf).map(List)
    }
}

/// Go `journalProgress`: stores the generator progress marker (and statistics) into the
/// database.
pub(crate) fn journal_progress(db: &dyn KeyValueWriter, marker: Option<&[u8]>, stats: Option<&GeneratorStats>) {
    let mut entry = JournalGenerator { wiping: false, done: marker.is_none(), marker: marker.unwrap_or(&[]).to_vec(), ..Default::default() };
    if let Some(stats) = stats {
        entry.accounts = stats.accounts;
        entry.slots = stats.slots;
        entry.storage = stats.storage;
    }
    let blob = quorum_rlp::encode(&entry);
    let logstr = match marker {
        None => "done".to_string(),
        Some(m) if m.is_empty() => "empty".to_string(),
        Some(m) if m.len() == 32 => format!("{:#x}", Hex(m)),
        Some(m) => format!("{:#x}:{:#x}", Hex(&m[..32.min(m.len())]), Hex(&m[32.min(m.len())..])),
    };
    log::debug!("Journalled generator progress progress={logstr}");
    rawdb::write_snapshot_generator(db, &blob);
}

/// `%#x` of a byte slice.
pub(crate) struct Hex<'a>(pub &'a [u8]);

impl std::fmt::Debug for Hex<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#x}", self)
    }
}

impl std::fmt::LowerHex for Hex<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if f.alternate() {
            f.write_str("0x")?;
        }
        for b in self.0 {
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}

/// Go `loadAndParseJournal`: tries to parse the snapshot journal in latest format. The
/// generator entry has been decoded by the caller already.
fn load_and_parse_journal(db: &dyn KeyValueStore, base: &Arc<DiskLayer>) -> Result<Layer> {
    let journal = rawdb::read_snapshot_journal(db);
    if journal.is_empty() {
        log::warn!("Loaded snapshot journal diskroot={:#x} diffs=missing", Hex(&base.root.0));
        return Ok(Layer::Disk(base.clone()));
    }
    let mut r = Stream::from_bytes(&journal, 0);
    // Firstly, resolve the first element as the journal version
    let version = match r.uint() {
        Ok(v) => v,
        Err(e) => {
            log::warn!("Failed to resolve the journal version error={e}");
            return Ok(Layer::Disk(base.clone()));
        }
    };
    if version != JOURNAL_VERSION {
        log::warn!("Discarded the snapshot journal with wrong version required={JOURNAL_VERSION} got={version}");
        return Ok(Layer::Disk(base.clone()));
    }
    // Secondly, resolve the disk layer root, ensure it's continuous with disk layer. Note now
    // we can ensure it's the snapshot journal correctly formatted.
    let root: Hash = match r.decode() {
        Ok(h) => h,
        Err(_) => return Err(Error::other("missing disk layer root")),
    };
    if root != base.root {
        log::warn!("Loaded snapshot journal diskroot={:#x} diffs=unmatched", Hex(&base.root.0));
        return Ok(Layer::Disk(base.clone()));
    }
    // Load all the snapshot diffs from the journal
    let snapshot = load_diff_layers(Layer::Disk(base.clone()), &mut r)?;
    log::debug!("Loaded snapshot journal diskroot={:#x} diffhead={:#x}", Hex(&base.root.0), Hex(&snapshot.root().0));
    Ok(snapshot)
}

/// Go `loadSnapshot`: loads a pre-existing state snapshot backed by a key-value store. The
/// returned layer is the head of the loaded snapshot; `Ok(None)` means the snapshot was
/// disabled (syncing).
pub(crate) fn load_snapshot(
    diskdb: &Arc<dyn KeyValueStore>,
    triedb: &Arc<TrieDatabase>,
    cache: usize,
    root: &Hash,
    recovery: bool,
) -> Result<Option<Layer>> {
    // If snapshotting is disabled (initial sync in progress), don't do anything, wait for the
    // chain to permit us to do something meaningful
    if rawdb::read_snapshot_disabled(&**diskdb) {
        return Ok(None);
    }
    // Retrieve the block number and hash of the snapshot, failing if no snapshot is present in
    // the database (or crashed mid-update).
    let base_root = rawdb::read_snapshot_root(&**diskdb);
    if base_root == Hash::ZERO {
        return Err(Error::other("missing or corrupted snapshot"));
    }
    // Retrieve the disk layer generator. It must exist, no matter the snapshot is fully
    // generated or not. Otherwise the entire disk layer is invalid.
    let generator_blob = rawdb::read_snapshot_generator(&**diskdb);
    if generator_blob.is_empty() {
        log::warn!("Failed to load new-format journal error=missing snapshot generator");
        return Err(Error::other("missing snapshot generator"));
    }
    let generator: JournalGenerator = match quorum_rlp::decode(&generator_blob) {
        Ok(g) => g,
        Err(e) => {
            let err = Error::Other(format!("failed to decode snapshot generator: {e}"));
            log::warn!("Failed to load new-format journal error={err}");
            return Err(err);
        }
    };
    // The generator (if it's still running) is created together with the layer, but only
    // started once everything loaded fine.
    let (gen_pending, gen_abort, abort_rx) = if !generator.done {
        let (tx, rx) = channel();
        (Some(Pending::new()), Some(tx), Some(rx))
    } else {
        (None, None, None)
    };
    let base = Arc::new(DiskLayer {
        diskdb: diskdb.clone(),
        triedb: triedb.clone(),
        cache: Arc::new(FastCache::new(cache * 1024 * 1024)),
        root: base_root,
        inner: std::sync::RwLock::new(DiskInner {
            stale: false,
            gen_marker: if generator.done { None } else { Some(generator.marker.clone()) },
        }),
        gen_pending,
        gen_abort,
    });
    let snapshot = match load_and_parse_journal(&**diskdb, &base) {
        Ok(s) => s,
        Err(e) => {
            log::warn!("Failed to load new-format journal error={e}");
            return Err(e);
        }
    };
    // Entire snapshot journal loaded, sanity check the head. If the loaded snapshot is not
    // matched with current state root, print a warning log or discard the entire snapshot it's
    // not usable in this state.
    let head = snapshot.root();
    if head != *root {
        if !recovery {
            return Err(Error::Other(format!(
                "head doesn't match snapshot: have {:#x}, want {:#x}",
                Hex(&head.0),
                Hex(&root.0)
            )));
        }
        log::warn!("Snapshot is not continuous with chain snaproot={:#x} chainroot={:#x}", Hex(&head.0), Hex(&root.0));
    }
    // Everything loaded correctly, resume any suspended operations
    if !generator.done {
        // Whether or not the generator is running, the origin is the leading 8 bytes of the marker
        let origin = if generator.marker.len() >= 8 { u64::from_be_bytes(generator.marker[..8].try_into().unwrap()) } else { 0 };
        let stats = GeneratorStats {
            origin,
            start: Instant::now(),
            accounts: generator.accounts,
            slots: generator.slots,
            storage: generator.storage,
        };
        crate::generate::spawn_generator(base.clone(), stats, abort_rx.unwrap());
    }
    Ok(Some(snapshot))
}

/// Go `loadDiffLayer`: reads the next sections of a snapshot journal, reconstructing a new
/// diff layer on top of the given one, and so on until the journal is exhausted.
fn load_diff_layers(mut parent: Layer, r: &mut Stream<&[u8]>) -> Result<Layer> {
    loop {
        // Read the next diff journal entry
        let root: Hash = match r.decode() {
            Ok(h) => h,
            Err(quorum_rlp::Error::Eof) => return Ok(parent),
            Err(e) => return Err(Error::Other(format!("load diff root: {e}"))),
        };
        let destructs: List<JournalDestruct> =
            r.decode().map_err(|e| Error::Other(format!("load diff destructs: {e}")))?;
        let destruct_set: HashSet<Hash> = destructs.0.into_iter().map(|e| e.hash).collect();

        let accounts: List<JournalAccount> =
            r.decode().map_err(|e| Error::Other(format!("load diff accounts: {e}")))?;
        let mut account_data: HashMap<Hash, Vec<u8>> = HashMap::with_capacity(accounts.0.len());
        for entry in accounts.0 {
            // RLP loses nil-ness, but `[]byte{}` is not a valid item, so reinterpret that
            account_data.insert(entry.hash, entry.blob);
        }
        let storage: List<JournalStorage> =
            r.decode().map_err(|e| Error::Other(format!("load diff storage: {e}")))?;
        let mut storage_data: HashMap<Hash, HashMap<Hash, Vec<u8>>> = HashMap::with_capacity(storage.0.len());
        for entry in storage.0 {
            let mut slots = HashMap::with_capacity(entry.keys.len());
            for (i, key) in entry.keys.iter().enumerate() {
                // RLP loses nil-ness, but `[]byte{}` is not a valid item, so reinterpret that
                // (a missing value is the Go index out of range panic)
                slots.insert(*key, entry.vals[i].clone());
            }
            storage_data.insert(entry.hash, slots);
        }
        parent = Layer::Diff(DiffLayer::new(parent, root, destruct_set, account_data, storage_data));
    }
}

impl DiskLayer {
    /// Go `diskLayer.Journal`: terminates any pending snapshot generator, marks the disk layer
    /// as stale and writes the generator progress into the database.
    pub(crate) fn journal(&self, _buffer: &mut Vec<u8>) -> Result<Hash> {
        // If the snapshot is currently being generated, abort it
        let mut stats = None;
        if self.gen_abort.is_some() {
            stats = self.abort_generation();
            if let Some(stats) = &stats {
                stats.log("Journalling in-progress snapshot", &self.root, self.gen_marker().as_deref());
            }
        }
        // Ensure the layer didn't get stale
        let g = self.inner.read().unwrap();
        if g.stale {
            return Err(Error::SnapshotStale);
        }
        // Write out the generator marker. Note it's a standalone disk layer generator which is
        // not mixed with journal. It's ok if the generator is persisted while journal is not.
        journal_progress(&*self.diskdb, g.gen_marker.as_deref(), stats.as_ref());
        log::debug!("Journalled disk layer root={:#x}", Hex(&self.root.0));
        Ok(self.root)
    }
}

impl DiffLayer {
    /// Go `diffLayer.Journal`: writes the memory layer contents into a buffer to be stored in
    /// the database as the snapshot journal.
    pub(crate) fn journal(&self, buffer: &mut Vec<u8>) -> Result<Hash> {
        // Journal the parent first
        let parent = self.parent();
        let base = parent.journal(buffer)?;
        // Ensure the layer didn't get stale
        let g = self.inner.read().unwrap();
        if self.stale() {
            return Err(Error::SnapshotStale);
        }
        // Everything below was journalled, persist this layer too
        self.root.rlp_append(buffer);

        let mut out = Vec::new();
        encode_list(&mut out, |o| {
            for hash in g.destruct_set.iter() {
                encode_list(o, |e| hash.rlp_append(e));
            }
        });
        buffer.extend_from_slice(&out);

        out.clear();
        encode_list(&mut out, |o| {
            for (hash, blob) in g.account_data.iter() {
                encode_list(o, |e| {
                    hash.rlp_append(e);
                    blob.rlp_append(e);
                });
            }
        });
        buffer.extend_from_slice(&out);

        out.clear();
        encode_list(&mut out, |o| {
            for (hash, slots) in g.storage_data.iter() {
                encode_list(o, |e| {
                    hash.rlp_append(e);
                    encode_list(e, |k| {
                        for key in slots.keys() {
                            key.rlp_append(k);
                        }
                    });
                    encode_list(e, |v| {
                        for val in slots.values() {
                            val.rlp_append(v);
                        }
                    });
                });
            }
        });
        buffer.extend_from_slice(&out);
        log::debug!("Journalled diff layer root={:#x} parent={:#x}", Hex(&self.root.0), Hex(&parent.root().0));
        Ok(base)
    }
}
