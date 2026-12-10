//! Port of `core/state/database.go`: wraps access to tries and contract code.

use quorum_common::{keccak256, Hash};
use quorum_ethdb::rawdb::{self, AccountExtraDataLinker};
use quorum_ethdb::{
    Batch, Batcher, Closer, Compacter, Database, DbIterator, Iteratee, KeyValueReader, KeyValueWriter, Result as DbResult,
    Stater,
};
use quorum_trie::{Config as TrieConfig, MissingNodeError, SecureTrie};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Number of codehash->size associations to keep.
pub const CODE_SIZE_CACHE_SIZE: usize = 100000;
/// Cache size granted for caching clean code.
pub const CODE_CACHE_SIZE: usize = 64 * 1024 * 1024;

/// A size-bounded clean-code cache (the counterpart of Go's `fastcache`): when the byte budget
/// is exceeded the cache is flushed.
#[derive(Default)]
pub struct CodeCache {
    map: HashMap<Hash, Arc<Vec<u8>>>,
    bytes: usize,
}

impl CodeCache {
    fn get(&self, h: &Hash) -> Option<Arc<Vec<u8>>> {
        self.map.get(h).cloned()
    }
    fn set(&mut self, h: Hash, code: Arc<Vec<u8>>) {
        if self.bytes + code.len() > CODE_CACHE_SIZE {
            self.map.clear();
            self.bytes = 0;
        }
        self.bytes += code.len();
        self.map.insert(h, code);
    }
}

/// Adapts a full `ethdb.Database` to the `KeyValueStore` the trie database wants.
pub(crate) struct KvAdapter(pub(crate) Arc<dyn Database>);

impl KeyValueReader for KvAdapter {
    fn has(&self, key: &[u8]) -> DbResult<bool> {
        self.0.has(key)
    }
    fn get(&self, key: &[u8]) -> DbResult<Vec<u8>> {
        self.0.get(key)
    }
}
impl KeyValueWriter for KvAdapter {
    fn put(&self, key: &[u8], value: &[u8]) -> DbResult<()> {
        self.0.put(key, value)
    }
    fn delete(&self, key: &[u8]) -> DbResult<()> {
        self.0.delete(key)
    }
}
impl Batcher for KvAdapter {
    fn new_batch(&self) -> Box<dyn Batch> {
        self.0.new_batch()
    }
}
impl Iteratee for KvAdapter {
    fn new_iterator(&self, prefix: &[u8], start: &[u8]) -> Box<dyn DbIterator> {
        self.0.new_iterator(prefix, start)
    }
}
impl Stater for KvAdapter {
    fn stat(&self, property: &str) -> DbResult<String> {
        self.0.stat(property)
    }
}
impl Compacter for KvAdapter {
    fn compact(&self, start: &[u8], limit: &[u8]) -> DbResult<()> {
        self.0.compact(start, limit)
    }
}
impl Closer for KvAdapter {
    fn close(&self) -> DbResult<()> {
        self.0.close()
    }
}

/// Go `cachingDB`, the only implementation of `state.Database`.
pub struct StateDatabase {
    db: Arc<quorum_trie::Database>,
    code_size_cache: Mutex<HashMap<Hash, usize>>,
    code_cache: Mutex<CodeCache>,
    /// Quorum: maintains the mapping between the state root and the AccountExtraData root.
    account_extra_data_linker: Box<dyn AccountExtraDataLinker>,
}

impl StateDatabase {
    /// Go `NewDatabase`: creates a backing store for state. The returned database is safe for
    /// concurrent use, but does not retain any recent trie nodes in memory.
    pub fn new(db: Arc<dyn Database>) -> Arc<StateDatabase> {
        Self::with_config(db, None)
    }

    /// Go `NewDatabaseWithConfig`.
    pub fn with_config(db: Arc<dyn Database>, config: Option<&TrieConfig>) -> Arc<StateDatabase> {
        let kv: Arc<dyn quorum_ethdb::KeyValueStore> = Arc::new(KvAdapter(db.clone()));
        Arc::new(StateDatabase {
            db: quorum_trie::Database::with_config(kv, config),
            code_size_cache: Mutex::new(HashMap::new()),
            code_cache: Mutex::new(CodeCache::default()),
            account_extra_data_linker: Box::new(rawdb::new_account_extra_data_linker(db)),
        })
    }

    pub fn account_extra_data_linker(&self) -> &dyn AccountExtraDataLinker {
        &*self.account_extra_data_linker
    }

    /// OpenTrie opens the main account trie at a specific root hash.
    pub fn open_trie(&self, root: Hash) -> Result<SecureTrie, MissingNodeError> {
        SecureTrie::new(root, self.db.clone())
    }

    /// OpenStorageTrie opens the storage trie of an account.
    pub fn open_storage_trie(&self, _addr_hash: &Hash, root: Hash) -> Result<SecureTrie, MissingNodeError> {
        SecureTrie::new(root, self.db.clone())
    }

    /// ContractCode retrieves a particular contract's code.
    pub fn contract_code(&self, _addr_hash: &Hash, code_hash: &Hash) -> Result<Arc<Vec<u8>>, String> {
        if let Some(code) = self.code_cache.lock().unwrap().get(code_hash) {
            if !code.is_empty() {
                return Ok(code);
            }
        }
        let code = rawdb::read_code(&**self.db.disk_db(), code_hash);
        if !code.is_empty() {
            let code = Arc::new(code);
            self.code_cache.lock().unwrap().set(*code_hash, code.clone());
            self.add_code_size(*code_hash, code.len());
            return Ok(code);
        }
        Err("not found".into())
    }

    /// ContractCodeWithPrefix: only checks the new (prefixed) db scheme.
    pub fn contract_code_with_prefix(&self, _addr_hash: &Hash, code_hash: &Hash) -> Result<Arc<Vec<u8>>, String> {
        if let Some(code) = self.code_cache.lock().unwrap().get(code_hash) {
            if !code.is_empty() {
                return Ok(code);
            }
        }
        let code = rawdb::read_code_with_prefix(&**self.db.disk_db(), code_hash);
        if !code.is_empty() {
            let code = Arc::new(code);
            self.code_cache.lock().unwrap().set(*code_hash, code.clone());
            self.add_code_size(*code_hash, code.len());
            return Ok(code);
        }
        Err("not found".into())
    }

    fn add_code_size(&self, h: Hash, n: usize) {
        let mut c = self.code_size_cache.lock().unwrap();
        if c.len() >= CODE_SIZE_CACHE_SIZE {
            c.clear();
        }
        c.insert(h, n);
    }

    /// ContractCodeSize retrieves a particular contracts code's size.
    pub fn contract_code_size(&self, addr_hash: &Hash, code_hash: &Hash) -> Result<usize, String> {
        if let Some(n) = self.code_size_cache.lock().unwrap().get(code_hash) {
            return Ok(*n);
        }
        self.contract_code(addr_hash, code_hash).map(|c| c.len())
    }

    /// TrieDB retrieves any intermediate trie-node caching layer.
    pub fn trie_db(&self) -> &Arc<quorum_trie::Database> {
        &self.db
    }
}

#[allow(dead_code)]
pub(crate) fn keccak_hash(b: &[u8]) -> Hash {
    keccak256(b)
}
