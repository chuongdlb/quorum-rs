//! Port of `trie/secure_trie.go`.

use std::collections::HashMap;
use std::sync::Arc;

use quorum_common::Hash;
use crate::keccak::keccak256;

use crate::database::Database;
use crate::errors::MissingNodeError;
use crate::iterator::NodeIterator;
use crate::trie::{GetNodeError, LeafCallback, Trie};

/// Go `SecureTrie`: wraps a trie with key hashing. In a secure trie, all access operations
/// hash the key using keccak256. This prevents calling code from creating long chains of nodes
/// that increase the access time.
///
/// Contrary to a regular trie, a `SecureTrie` can only be created with `new` and must have an
/// attached database. The database also stores the preimage of each key.
///
/// `SecureTrie` is not safe for concurrent use.
pub struct SecureTrie {
    trie: Trie,
    sec_key_cache: HashMap<[u8; 32], Vec<u8>>,
}

impl SecureTrie {
    /// Go `NewSecure`: creates a trie with an existing root node from a backing database and
    /// optional intermediate in-memory node pool.
    ///
    /// If root is the zero hash or the sha3 hash of an empty string, the trie is initially
    /// empty. Otherwise, a `MissingNodeError` is returned if the root node cannot be found.
    pub fn new(root: Hash, db: Arc<Database>) -> Result<SecureTrie, MissingNodeError> {
        let trie = Trie::new(root, db)?;
        Ok(SecureTrie { trie, sec_key_cache: HashMap::new() })
    }

    /// Go `Get`: returns the value for key stored in the trie.
    pub fn get(&mut self, key: &[u8]) -> Option<Vec<u8>> {
        match self.try_get(key) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("ERROR Unhandled trie error: {e}");
                None
            }
        }
    }

    /// Go `TryGet`.
    pub fn try_get(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, MissingNodeError> {
        self.trie.try_get(&keccak256(key).0)
    }

    /// Go `TryGetNode`: attempts to retrieve a trie node by compact-encoded path.
    #[allow(clippy::type_complexity)]
    pub fn try_get_node(&mut self, path: &[u8]) -> Result<(Option<Vec<u8>>, usize), (usize, GetNodeError)> {
        self.trie.try_get_node(path)
    }

    /// Go `Update`.
    pub fn update(&mut self, key: &[u8], value: &[u8]) {
        if let Err(e) = self.try_update(key, value) {
            eprintln!("ERROR Unhandled trie error: {e}");
        }
    }

    /// Go `TryUpdate`.
    pub fn try_update(&mut self, key: &[u8], value: &[u8]) -> Result<(), MissingNodeError> {
        let hk = keccak256(key).0;
        self.trie.try_update(&hk, value)?;
        self.sec_key_cache.insert(hk, key.to_vec());
        Ok(())
    }

    /// Go `Delete`.
    pub fn delete(&mut self, key: &[u8]) {
        if let Err(e) = self.try_delete(key) {
            eprintln!("ERROR Unhandled trie error: {e}");
        }
    }

    /// Go `TryDelete`.
    pub fn try_delete(&mut self, key: &[u8]) -> Result<(), MissingNodeError> {
        let hk = keccak256(key).0;
        self.sec_key_cache.remove(&hk);
        self.trie.try_delete(&hk)
    }

    /// Go `GetKey`: returns the sha3 preimage of a hashed key that was previously used to
    /// store a value.
    pub fn get_key(&self, sha_key: &[u8]) -> Option<Vec<u8>> {
        if sha_key.len() == 32 {
            let mut k = [0u8; 32];
            k.copy_from_slice(sha_key);
            if let Some(key) = self.sec_key_cache.get(&k) {
                return Some(key.clone());
            }
        }
        self.trie.db().preimage(&Hash::from_slice(sha_key))
    }

    /// Go `Commit`: writes all nodes and the secure hash pre-images to the trie's database.
    /// Nodes are stored with their sha3 hash as the key.
    ///
    /// Committing flushes nodes from memory. Subsequent Get calls will load nodes from the
    /// database.
    pub fn commit(&mut self, onleaf: Option<&mut LeafCallback<'_>>) -> Hash {
        // Write all the pre-images to the actual disk database
        if !self.sec_key_cache.is_empty() {
            if self.trie.db().has_preimages() {
                // Ugly direct check but avoids the below write lock
                self.trie
                    .db()
                    .insert_preimages(self.sec_key_cache.iter().map(|(hk, key)| (Hash(*hk), key.as_slice())));
            }
            self.sec_key_cache = HashMap::new();
        }
        // Commit the trie to its intermediate node database
        self.trie.commit(onleaf)
    }

    /// Go `Hash`: returns the root hash of SecureTrie. It does not write to the database and
    /// can be used even if the trie doesn't have one.
    pub fn hash(&mut self) -> Hash {
        self.trie.hash()
    }

    /// Go `NodeIterator`.
    pub fn node_iterator(&mut self, start: &[u8]) -> Box<dyn NodeIterator> {
        self.trie.node_iterator(start)
    }

    /// The underlying trie.
    pub fn trie(&mut self) -> &mut Trie {
        &mut self.trie
    }
}

impl Clone for SecureTrie {
    /// Go `Copy`: the copy shares the trie nodes but starts with an empty secure key cache (Go
    /// resets the cache of a copy on first use because it does not own it).
    fn clone(&self) -> SecureTrie {
        SecureTrie { trie: self.trie.clone(), sec_key_cache: HashMap::new() }
    }
}
